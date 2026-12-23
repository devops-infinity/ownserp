use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::error::{Error, Result, io};
use crate::utc::unix_now;
use crate::work_states::{self, LEDGER_REPLACED, LEDGER_ROW_CUT, Report};

use super::callers::{CallerBook, ChainUse, Spend};
use super::file::{FileId, file_identity, file_label, file_len, lock_down_file};
use super::heal::newer_format_error;
use super::inner::{Queued, is_abandoned, is_bookkeeping, is_carried};
use super::reservations::SettledClaims;
use super::{LedgerRow, Totals, record_credits};

pub(super) const MAX_LINE_BYTES: usize = 1024 * 1024;
pub(super) const GENESIS: &str = "genesis";
pub(super) const LEDGER_VERSION: u64 = 1;

#[derive(Clone, Debug)]
pub(super) struct Cursor {
    pub(super) offset: u64,
    pub(super) seq: u64,
    pub(super) last_hash: String,
    pub(super) totals: Totals,
    pub(super) recorded_claim_ids: Vec<String>,
    pub(super) settled: SettledClaims,
    pub(super) callers: CallerBook,
    pub(super) per_caller: BTreeMap<String, Totals>,
    costliest_call: u64,
}

impl Cursor {
    pub(super) fn genesis() -> Self {
        Self {
            offset: 0,
            seq: 0,
            last_hash: String::from(GENESIS),
            totals: Totals::default(),
            recorded_claim_ids: Vec::new(),
            settled: SettledClaims::default(),
            callers: CallerBook::default(),
            per_caller: BTreeMap::new(),
            costliest_call: 0,
        }
    }

    pub(super) fn absorb(&mut self, row: &LedgerRow) {
        accumulate(&mut self.totals, row);
        if !is_bookkeeping(&row.tool, &row.status) {
            self.costliest_call = self.costliest_call.max(row_credits(row));
        }
        if is_abandoned(&row.tool, &row.status) && !row.args_hash.is_empty() {
            self.recorded_claim_ids.push(row.args_hash.clone());
        }
        if let Some(settles) = &row.settles {
            self.settled.note(settles, row.caller.as_deref());
        }
        if let Some(caller) = &row.caller {
            accumulate(self.per_caller.entry(caller.clone()).or_default(), row);
            let spend = Spend {
                ts_unix: row.ts_unix,
                credits: row_credits(row),
                calls: row_calls(row),
            };
            self.callers.note(caller, spend, unix_now());
        }
    }

    pub(super) fn chain_use(&self, callers: &[String]) -> ChainUse {
        let now_unix = unix_now();
        ChainUse {
            credits: self.totals.credits,
            costliest_call: self.costliest_call,
            days: callers
                .iter()
                .map(|caller| (caller.clone(), self.callers.day(caller, now_unix)))
                .collect(),
        }
    }
}

fn row_credits(row: &LedgerRow) -> u64 {
    u64::from(row.credits_actual.unwrap_or(row.credits_estimated))
}

#[derive(Debug)]
pub(super) struct ChainState {
    pub(super) cursor: Cursor,
    pub(super) identity: Option<FileId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum WriteFault {
    #[default]
    None,
    #[cfg(test)]
    Sync,
    #[cfg(test)]
    SyncAndTruncate,
}

impl WriteFault {
    const fn fails_sync(self) -> bool {
        match self {
            Self::None => false,
            #[cfg(test)]
            Self::Sync | Self::SyncAndTruncate => true,
        }
    }

    const fn fails_truncate(self) -> bool {
        match self {
            Self::None => false,
            #[cfg(test)]
            Self::Sync => false,
            #[cfg(test)]
            Self::SyncAndTruncate => true,
        }
    }
}

pub(super) enum Written {
    Row(LedgerRow),
    Rejected(Error, u32),
    Unwritten(Queued),
}

pub(super) struct BatchReport {
    pub(super) items: Vec<Written>,
    pub(super) failure: Option<Error>,
}

type Slot = std::result::Result<(Queued, LedgerRow), (Error, u32)>;

struct EncodedBatch {
    slots: Vec<Slot>,
    lines: String,
    seq: u64,
    last_hash: String,
}

pub(super) enum Line {
    Blank,
    Row(Box<LedgerRow>),
    Garbage(serde_json::Error),
}

impl ChainState {
    pub(super) fn sync_with(
        &mut self,
        file: &File,
        path: &Path,
        should_repair: bool,
    ) -> Result<()> {
        let identity = file_identity(file)?;
        if identity != self.identity {
            let old = self.identity;
            let read = (self.cursor.offset, self.cursor.last_hash.clone());
            self.reload(file, path, should_repair, identity)?;
            if old.is_some_and(|old| !is_archived(path, old, &read)) {
                tell_replaced(path, "the ledger file was removed or replaced");
            }
            return Ok(());
        }
        self.catch_up(file, path, should_repair)
    }

    fn reload(
        &mut self,
        file: &File,
        path: &Path,
        should_repair: bool,
        identity: Option<FileId>,
    ) -> Result<()> {
        let mut cursor = load_chain(file, path)?;
        settle_tail(file, path, &mut cursor, should_repair)?;
        lock_down_file(path, file)?;
        self.cursor = cursor;
        self.identity = identity;
        Ok(())
    }

    fn catch_up(&mut self, file: &File, path: &Path, should_repair: bool) -> Result<()> {
        let file_len = file_len(file)?;
        if file_len < self.cursor.offset {
            tracing::warn!(
                path = %path.display(),
                length = file_len,
                read = self.cursor.offset,
                "the ledger is shorter than the part this process already read; reading its chain again from the start"
            );
            self.reload(file, path, should_repair, self.identity)?;
            tell_replaced(path, "the ledger file is shorter than it was");
            return Ok(());
        }
        if file_len == self.cursor.offset {
            return Ok(());
        }
        let mut next = self.cursor.clone();
        let extended = extend_chain(file, path, &mut next)
            .and_then(|()| settle_tail(file, path, &mut next, should_repair));
        if let Err(error) = extended {
            tracing::warn!(
                path = %path.display(),
                %error,
                "the ledger does not continue the part this process already read; reading its chain again from the start"
            );
            self.reload(file, path, should_repair, self.identity)?;
            tell_replaced(path, "the ledger file was written anew by something else");
            return Ok(());
        }
        self.cursor = next;
        Ok(())
    }

    pub(super) fn write_batch(
        &mut self,
        file: &File,
        path: &Path,
        batch: Vec<Queued>,
        fault: WriteFault,
    ) -> BatchReport {
        let encoded = encode_batch(batch, self.cursor.seq, &self.cursor.last_hash);
        let (kept, failure) = self.commit_batch(file, path, &encoded, fault);
        BatchReport {
            items: settle_slots(encoded.slots, kept),
            failure,
        }
    }

    fn commit_batch(
        &mut self,
        file: &File,
        path: &Path,
        encoded: &EncodedBatch,
        fault: WriteFault,
    ) -> (usize, Option<Error>) {
        let rows: Vec<&LedgerRow> = encoded
            .slots
            .iter()
            .filter_map(|slot| slot.as_ref().ok().map(|(_, row)| row))
            .collect();
        if encoded.lines.is_empty() {
            return (rows.len(), None);
        }
        let start = self.cursor.offset;
        match append_and_sync(file, encoded.lines.as_bytes(), fault) {
            Ok(()) => {
                for row in &rows {
                    self.cursor.absorb(row);
                }
                self.cursor.seq = encoded.seq;
                self.cursor.last_hash.clone_from(&encoded.last_hash);
                self.cursor.offset = start.saturating_add(encoded.lines.len() as u64);
                (rows.len(), None)
            }
            Err(source) => (
                undo_failed_write(file, path, start, &rows, fault),
                Some(Error::Io {
                    context: "writing and syncing the ledger",
                    source,
                }),
            ),
        }
    }
}

/// Whether a rotation or a repair kept the old file beside the new one, as a link or as a copy of what was read.
fn is_archived(path: &Path, old: FileId, read: &(u64, String)) -> bool {
    let (Some(folder), Some(stem)) = (path.parent(), path.file_stem().and_then(OsStr::to_str))
    else {
        return false;
    };
    let Ok(listing) = std::fs::read_dir(folder) else {
        return false;
    };
    let prefix = format!("{stem}-");
    listing.flatten().any(|found| {
        let is_named_so = found
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(&prefix));
        if !is_named_so {
            return false;
        }
        File::open(found.path()).is_ok_and(|kept| {
            let is_linked = file_identity(&kept).is_ok_and(|identity| identity == Some(old));
            is_linked || holds_what_was_read(&kept, read).unwrap_or(false)
        })
    })
}

/// Whether the row that this process read last ends at the same place of this file.
fn holds_what_was_read(kept: &File, (end, last_hash): &(u64, String)) -> std::io::Result<bool> {
    // A row ends with its hash, so the last part of the row is enough.
    const TAIL_BYTES: u64 = 256;
    let start = end.saturating_sub(TAIL_BYTES);
    let mut tail = Vec::new();
    let mut reader = kept;
    reader.seek(SeekFrom::Start(start))?;
    reader
        .take(end.saturating_sub(start))
        .read_to_end(&mut tail)?;
    let row_end = format!("\"{last_hash}\"}}\n");
    Ok(*end == 0 || tail.ends_with(row_end.as_bytes()))
}

// `ownserp audit remove` also takes the mark of every running server away, and that is no loss.
fn tell_replaced(path: &Path, what: &str) {
    let Some(ledger_dir) = path.parent() else {
        return;
    };
    if work_states::has_own_mark(ledger_dir) == Some(true) {
        let message = format!("{what} while ownserp ran, so what it held before is gone");
        work_states::note_event(ledger_dir, &Report::new(&LEDGER_REPLACED, ""), &message);
    }
}

fn encode_batch(batch: Vec<Queued>, seq: u64, previous: &str) -> EncodedBatch {
    let mut encoded = EncodedBatch {
        slots: Vec::with_capacity(batch.len()),
        lines: String::new(),
        seq,
        last_hash: previous.to_owned(),
    };
    for queued in batch {
        match encode_row(&queued, encoded.seq.saturating_add(1), &encoded.last_hash) {
            Ok((row, line)) => {
                encoded.seq = row.seq;
                encoded.last_hash.clone_from(&row.hash);
                encoded.lines.push_str(&line);
                encoded.slots.push(Ok((queued, row)));
            }
            Err(error) => {
                let credits = record_credits(&queued.record);
                encoded.slots.push(Err((error, credits)));
            }
        }
    }
    encoded
}

fn settle_slots(slots: Vec<Slot>, kept: usize) -> Vec<Written> {
    let mut position = 0usize;
    slots
        .into_iter()
        .map(|slot| match slot {
            Err((error, credits)) => Written::Rejected(error, credits),
            Ok((queued, row)) => {
                let on_disk = position < kept;
                position = position.saturating_add(1);
                if on_disk {
                    Written::Row(row)
                } else {
                    Written::Unwritten(queued)
                }
            }
        })
        .collect()
}

fn encode_row(queued: &Queued, seq: u64, previous: &str) -> Result<(LedgerRow, String)> {
    let record = &queued.record;
    let mut row = LedgerRow {
        seq,
        ts_unix: queued.observed_unix,
        tool: record.tool.clone(),
        endpoint: record.endpoint.clone(),
        args_hash: record.args_hash.clone(),
        credits_estimated: record.credits_estimated,
        credits_actual: record.credits_actual,
        batch_multiplier: record.batch_multiplier,
        duration_ms: record.duration_ms,
        status: record.status.clone(),
        response_bytes: record.response_bytes,
        tokens: record.tokens,
        tokens_saved: record.tokens_saved,
        cache_hit: record.cache_hit,
        caller: record.caller.clone(),
        carried_calls: 0,
        settles: queued.settles.clone(),
        v: LEDGER_VERSION,
        prev: previous.to_owned(),
        hash: String::new(),
    };
    row.hash = chain_hash(previous, &row);
    let mut line = serde_json::to_string(&row).map_err(|error| Error::Json {
        context: "encoding a ledger row",
        source: error,
    })?;
    line.push('\n');
    if line.len() > MAX_LINE_BYTES {
        return Err(Error::Ledger(format!(
            "a ledger row of {} bytes passes the {MAX_LINE_BYTES} byte cap, so the call was not recorded",
            line.len()
        )));
    }
    Ok((row, line))
}

fn write_at_end(file: &File, bytes: &[u8]) -> std::io::Result<()> {
    let mut writer = file;
    // A Windows handle is not in append mode, so the position is set under the exclusive lock.
    writer.seek(SeekFrom::End(0))?;
    writer.write_all(bytes)
}

fn append_and_sync(file: &File, bytes: &[u8], fault: WriteFault) -> std::io::Result<()> {
    write_at_end(file, bytes)?;
    if fault.fails_sync() {
        return Err(std::io::Error::other("injected sync failure"));
    }
    file.sync_data()
}

fn undo_failed_write(
    file: &File,
    path: &Path,
    start: u64,
    rows: &[&LedgerRow],
    fault: WriteFault,
) -> usize {
    let truncated = if fault.fails_truncate() {
        Err(std::io::Error::other("injected truncate failure"))
    } else {
        file.set_len(start)
    };
    if let Err(error) = truncated {
        tracing::error!(%error, "could not take back a ledger write that failed to sync");
    }
    let Ok(len) = file.metadata().map(|metadata| metadata.len()) else {
        return rows.len();
    };
    if len <= start {
        return 0;
    }
    let mut kept = 0usize;
    let _ = read_rows(file, path, start, false, |row| {
        if rows.get(kept).is_some_and(|ours| ours.hash == row.hash) {
            kept = kept.saturating_add(1);
            Ok(())
        } else {
            Err(Error::Ledger(
                "a row on disk is not one this batch wrote".into(),
            ))
        }
    });
    kept
}

pub(super) fn parse_line(raw: &[u8]) -> (Line, bool) {
    let is_terminated = raw.last() == Some(&b'\n');
    let body = raw.strip_suffix(b"\n").unwrap_or(raw);
    let text = String::from_utf8_lossy(body);
    if text.trim().is_empty() {
        return (Line::Blank, is_terminated);
    }
    let line = match serde_json::from_str::<LedgerRow>(&text) {
        Ok(row) => Line::Row(Box::new(row)),
        Err(error) => Line::Garbage(error),
    };
    (line, is_terminated)
}

pub(super) fn links(prev: &str, seq: u64, row: &LedgerRow) -> bool {
    row.seq == seq && row.prev == prev && row.hash == chain_hash(prev, row)
}

pub(super) fn read_line_capped<R: BufRead>(reader: &mut R) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let (used, newline) = {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                return Ok(if line.is_empty() { None } else { Some(line) });
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let used = newline.map_or(available.len(), |index| index.saturating_add(1));
            if line.len().saturating_add(used) > MAX_LINE_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("a ledger line passes the {MAX_LINE_BYTES} byte cap"),
                ));
            }
            let chunk = match available.get(..used) {
                Some(chunk) => chunk,
                None => available,
            };
            line.extend_from_slice(chunk);
            (used, newline.is_some())
        };
        reader.consume(used);
        if newline {
            return Ok(Some(line));
        }
    }
}

fn line_error(error: std::io::Error) -> Error {
    if error.kind() == std::io::ErrorKind::InvalidData {
        Error::Ledger(error.to_string())
    } else {
        Error::Io {
            context: "reading the ledger",
            source: error,
        }
    }
}

pub(super) fn reader_from(file: &File, start: u64) -> Result<BufReader<&File>> {
    let mut seeker = file;
    seeker
        .seek(SeekFrom::Start(start))
        .map_err(io("reading the ledger"))?;
    Ok(BufReader::new(file))
}

pub(super) fn read_rows<F>(
    file: &File,
    path: &Path,
    start: u64,
    is_strict: bool,
    visit: F,
) -> Result<(u64, u64)>
where
    F: FnMut(&LedgerRow) -> Result<()>,
{
    let mut reader = reader_from(file, start)?;
    let (rows, valid_len) = walk_reader(&mut reader, path, is_strict, visit)?;
    Ok((rows, start.saturating_add(valid_len)))
}

pub(super) fn load_chain(file: &File, path: &Path) -> Result<Cursor> {
    let mut cursor = Cursor::genesis();
    extend_chain(file, path, &mut cursor)?;
    Ok(cursor)
}

fn extend_chain(file: &File, path: &Path, cursor: &mut Cursor) -> Result<()> {
    let start = cursor.offset;
    let (_, valid_end) = read_rows(file, path, start, false, |row| {
        if !links(&cursor.last_hash, cursor.seq.saturating_add(1), row) {
            return Err(Error::Ledger(format!(
                "hash chain broken at sequence {} in {}",
                row.seq,
                file_label(path)
            )));
        }
        cursor.seq = row.seq;
        cursor.last_hash.clone_from(&row.hash);
        cursor.absorb(row);
        Ok(())
    })?;
    cursor.offset = valid_end;
    Ok(())
}

fn walk_reader<R, F>(
    reader: &mut R,
    path: &Path,
    is_strict: bool,
    mut visit: F,
) -> Result<(u64, u64)>
where
    R: BufRead,
    F: FnMut(&LedgerRow) -> Result<()>,
{
    let mut consumed = 0u64;
    let mut rows = 0u64;
    let mut valid_len = 0u64;
    while let Some(raw) = read_line_capped(reader).map_err(line_error)? {
        consumed = consumed.saturating_add(raw.len() as u64);
        match parse_line(&raw) {
            (Line::Blank, true) => valid_len = consumed,
            (Line::Blank, false) => {}
            (Line::Row(row), true) => {
                check_version(&row, path)?;
                visit(&row)?;
                rows = rows.saturating_add(1);
                valid_len = consumed;
            }
            (Line::Row(row), false) => {
                check_version(&row, path)?;
                unterminated_tail(is_strict, path, None)?;
                break;
            }
            (Line::Garbage(error), true) => {
                if let Some(version) = newer_version(&raw) {
                    return Err(newer_format_error(path, version));
                }
                return Err(Error::Ledger(format!("unreadable ledger line: {error}")));
            }
            (Line::Garbage(error), false) => {
                unterminated_tail(is_strict, path, Some(&error))?;
                break;
            }
        }
    }
    Ok((rows, valid_len))
}

fn unterminated_tail(
    is_strict: bool,
    path: &Path,
    parse_error: Option<&serde_json::Error>,
) -> Result<()> {
    match (is_strict, parse_error) {
        (true, None) => Err(Error::Ledger(format!(
            "{} ends with an unterminated line",
            file_label(path)
        ))),
        (true, Some(_)) => Err(Error::Ledger(format!(
            "{} ends with a partial line",
            file_label(path)
        ))),
        (false, None) => {
            tracing::warn!(
                path = %path.display(),
                "ignoring an unterminated final ledger line left by an interrupted write"
            );
            Ok(())
        }
        (false, Some(error)) => {
            tracing::warn!(
                path = %path.display(),
                %error,
                "ignoring a partial final ledger line left by an interrupted write"
            );
            Ok(())
        }
    }
}

fn check_version(row: &LedgerRow, path: &Path) -> Result<()> {
    if row.v > LEDGER_VERSION {
        return Err(newer_format_error(path, row.v));
    }
    Ok(())
}

pub(super) fn newer_version(raw: &[u8]) -> Option<u64> {
    serde_json::from_slice::<serde_json::Value>(raw)
        .ok()?
        .get("v")
        .and_then(serde_json::Value::as_u64)
        .filter(|version| *version > LEDGER_VERSION)
}

pub(super) fn settle_tail(
    file: &File,
    path: &Path,
    cursor: &mut Cursor,
    should_repair: bool,
) -> Result<()> {
    let file_len = file_len(file)?;
    if file_len <= cursor.offset {
        return Ok(());
    }
    let tail = linked_tail(file, path, cursor)?;
    if !should_repair {
        if cursor.seq == 0 && tail.is_none() {
            return Err(not_a_ledger(path));
        }
        return Ok(());
    }
    if let Some((row, tail_len)) = tail {
        write_at_end(file, b"\n")
            .and_then(|()| file.sync_data())
            .map_err(io("repairing the ledger's final row"))?;
        tracing::warn!(
            path = %path.display(),
            "kept a complete final ledger row that only lacked its newline"
        );
        cursor.offset = cursor.offset.saturating_add(tail_len).saturating_add(1);
        cursor.seq = row.seq;
        cursor.absorb(&row);
        cursor.last_hash = row.hash;
        return Ok(());
    }
    if cursor.seq == 0 {
        return Err(not_a_ledger(path));
    }
    file.set_len(cursor.offset)
        .map_err(io("trimming the ledger's partial final line"))?;
    tracing::warn!(
        path = %path.display(),
        removed = file_len.saturating_sub(cursor.offset),
        "truncated a partial final ledger line before appending"
    );
    if let Some(ledger_dir) = path.parent() {
        work_states::note_event(
            ledger_dir,
            &Report::new(&LEDGER_ROW_CUT, ""),
            "the last row of the ledger was only half written when a process stopped, so it was removed",
        );
    }
    Ok(())
}

fn not_a_ledger(path: &Path) -> Error {
    Error::Ledger(format!(
        "{} holds content that is not a ledger; point the ledger at a new file",
        file_label(path)
    ))
}

fn linked_tail(file: &File, path: &Path, cursor: &Cursor) -> Result<Option<(LedgerRow, u64)>> {
    let mut reader = file;
    reader
        .seek(SeekFrom::Start(cursor.offset))
        .map_err(io("reading the ledger"))?;
    let mut tail = Vec::new();
    reader
        .take(MAX_LINE_BYTES.saturating_add(1) as u64)
        .read_to_end(&mut tail)
        .map_err(io("reading the ledger"))?;
    if tail.is_empty() || tail.len() > MAX_LINE_BYTES || tail.contains(&b'\n') {
        return Ok(None);
    }
    let (Line::Row(row), _) = parse_line(&tail) else {
        return Ok(None);
    };
    check_version(&row, path)?;
    if !links(&cursor.last_hash, cursor.seq.saturating_add(1), &row) {
        return Ok(None);
    }
    Ok(Some((*row, tail.len() as u64)))
}

fn row_calls(row: &LedgerRow) -> u64 {
    if is_carried(&row.tool, &row.status) {
        row.carried_calls
    } else {
        u64::from(!is_bookkeeping(&row.tool, &row.status))
    }
}

pub(super) fn accumulate(totals: &mut Totals, row: &LedgerRow) {
    if row.caller.is_some() && is_carried(&row.tool, &row.status) {
        return;
    }
    let credits = row_credits(row);
    if !is_bookkeeping(&row.tool, &row.status) {
        totals.calls = totals.calls.saturating_add(1);
        if super::CallStatus::is_error_text(&row.status) {
            totals.errors = totals.errors.saturating_add(1);
        }
    }
    totals.credits = totals.credits.saturating_add(credits);
    totals.tokens = totals.tokens.saturating_add(row.tokens);
    totals.tokens_saved = totals.tokens_saved.saturating_add(row.tokens_saved);
    if row.cache_hit {
        totals.cache_hits = totals.cache_hits.saturating_add(1);
    }
    let entry = totals.per_tool.entry(row.tool.clone()).or_default();
    entry.calls = entry.calls.saturating_add(1);
    entry.credits = entry.credits.saturating_add(credits);
    entry.tokens = entry.tokens.saturating_add(row.tokens);
    if row.cache_hit {
        entry.cache_hits = entry.cache_hits.saturating_add(1);
    }
}

/// The part of a row that its hash covered in every release.
pub(super) fn link_payload(prev: &str, row: &LedgerRow) -> String {
    format!(
        "{prev}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
        row.seq,
        row.ts_unix,
        row.tool,
        row.endpoint,
        row.args_hash,
        row.credits_estimated,
        row.credits_actual
            .map_or_else(|| "-".to_owned(), |value| value.to_string()),
        row.batch_multiplier,
        row.duration_ms,
        row.status,
        row.response_bytes,
        row.tokens,
        row.tokens_saved,
        row.cache_hit,
    )
}

pub(super) fn chain_hash(prev: &str, row: &LedgerRow) -> String {
    let mut payload = link_payload(prev, row);
    payload.push('\u{1f}');
    payload.push_str(&row.v.to_string());
    if let Some(caller) = &row.caller {
        payload.push_str("\u{1f}caller:");
        payload.push_str(caller);
    }
    if row.carried_calls != 0 {
        payload.push_str("\u{1f}calls:");
        payload.push_str(&row.carried_calls.to_string());
    }
    hash_of(&payload)
}

pub(super) fn hash_of(payload: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(payload.as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::io::Write;

    use std::path::Path;

    use super::{
        GENESIS, MAX_LINE_BYTES, WriteFault, append_and_sync, chain_hash, hash_of, link_payload,
    };
    use crate::ledger::testing::{append_raw, line_of, record, row_with, write_rows};
    use crate::ledger::{Ledger, LedgerRow, LedgerState, verify};
    use crate::scratch_dir::ScratchDir;

    fn rewrite_in_place(path: &Path, bytes: &[u8]) {
        let mut file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(path)
            .expect("open in place");
        file.write_all(bytes).expect("rewrite in place");
    }

    fn lines_of(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .expect("read")
            .lines()
            .map(|line| format!("{line}\n"))
            .collect()
    }

    #[test]
    fn a_ledger_shortened_in_place_is_read_again_from_the_start() {
        let scratch = ScratchDir::new("ledger-shrunk-valid");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        for _ in 0..3 {
            ledger.append(record()).expect("append");
        }
        let lines = lines_of(&path);
        rewrite_in_place(&path, lines[..2].concat().as_bytes());
        assert_eq!(ledger.totals().expect("totals").calls, 2);
        assert!(
            ledger.reserve(crate::Credits::new(1)).is_ok(),
            "the shorter chain reserves"
        );
        assert_eq!(ledger.append(record()).expect("append").seq, 3);
        assert!(ledger.healthy());
        drop(ledger);
        assert_eq!(verify(&path).expect("chain verifies"), 3);
    }

    #[test]
    fn a_ledger_rewritten_in_place_past_the_part_already_read_is_read_from_the_start() {
        let scratch = ScratchDir::new("ledger-regrown");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        for _ in 0..3 {
            ledger.append(record()).expect("append");
        }
        let mut previous = GENESIS.to_owned();
        let mut text = String::new();
        for seq in 1..=5 {
            let row = row_with(seq, &previous, 1);
            previous.clone_from(&row.hash);
            text.push_str(&line_of(&row));
        }
        let read = std::fs::metadata(&path).expect("stat").len();
        assert!(
            text.len() as u64 > read,
            "the new chain must reach past the old offset"
        );
        rewrite_in_place(&path, text.as_bytes());
        assert!(
            ledger.reserve(crate::Credits::new(1)).is_ok(),
            "the rewritten chain reserves"
        );
        let totals = ledger.totals().expect("totals");
        assert_eq!((totals.calls, totals.credits), (5, 5));
        assert!(ledger.healthy());
        assert_eq!(ledger.append(record()).expect("append").seq, 6);
        drop(ledger);
        assert_eq!(verify(&path).expect("chain verifies"), 6);
    }

    #[test]
    fn a_ledger_shortened_in_place_to_a_damaged_chain_carries_its_rows() {
        let scratch = ScratchDir::new("ledger-shrunk-damaged");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        for _ in 0..3 {
            ledger.append(record()).expect("append");
        }
        let lines = lines_of(&path);
        rewrite_in_place(&path, format!("{}{}", lines[0], lines[2]).as_bytes());
        drop(
            ledger
                .reserve(crate::Credits::new(1))
                .expect("paid calls go on"),
        );
        assert_eq!(ledger.totals().expect("totals").credits, 2);
        assert_eq!(crate::ledger::damaged_ledgers(&path).len(), 1);
        drop(ledger);
    }

    #[test]
    fn an_unterminated_complete_row_that_does_not_link_is_trimmed_on_open() {
        let scratch = ScratchDir::new("ledger-unlinked-tail");
        let path = scratch.join("calls.jsonl");
        write_rows(&path, 2);
        let complete = std::fs::read(&path).expect("read");
        let last = serde_json::from_str::<LedgerRow>(lines_of(&path)[1].trim()).expect("row");
        for stray in [
            row_with(5, &last.hash, 1),
            row_with(3, "not-the-last-hash", 1),
        ] {
            std::fs::write(&path, &complete).expect("restore");
            append_raw(
                &path,
                serde_json::to_string(&stray).expect("row").as_bytes(),
            );
            let ledger = Ledger::open(&path).expect("open past an unlinked tail");
            assert_eq!(ledger.totals().expect("totals").calls, 2);
            drop(ledger);
            assert_eq!(std::fs::read(&path).expect("read"), complete);
            assert_eq!(verify(&path).expect("chain verifies"), 2);
        }
    }

    #[test]
    fn a_swap_to_unterminated_foreign_bytes_under_a_live_handle_is_not_a_ledger() {
        let scratch = ScratchDir::new("ledger-swap-foreign");
        let path = scratch.join("calls.jsonl");
        let ledger = Ledger::open(&path).expect("ledger");
        ledger.append(record()).expect("row");
        let foreign = scratch.join("foreign");
        std::fs::write(&foreign, b"hello").expect("foreign bytes");
        std::fs::rename(&foreign, &path).expect("swap the file");
        let message = ledger
            .totals()
            .expect_err("foreign bytes must be refused")
            .to_string();
        assert!(message.contains("not a ledger"), "{message}");
        assert_eq!(std::fs::read(&path).expect("read"), b"hello");
        drop(ledger);
    }

    #[test]
    fn a_ledger_row_hashes_to_its_golden_value_with_and_without_a_version() {
        let mut row = LedgerRow {
            seq: 1,
            ts_unix: 1_700_000_000,
            tool: "search".to_owned(),
            endpoint: "/search".to_owned(),
            args_hash: "a".repeat(64),
            credits_estimated: 1,
            credits_actual: None,
            batch_multiplier: 1,
            duration_ms: 2,
            status: "ok".to_owned(),
            response_bytes: 3,
            tokens: 4,
            tokens_saved: 5,
            cache_hit: false,
            caller: None,
            carried_calls: 0,
            settles: None,
            v: 0,
            prev: GENESIS.to_owned(),
            hash: String::new(),
        };
        assert_eq!(
            hash_of(&link_payload(GENESIS, &row)),
            "48d677ada3909643d37e7463954b5efa3e6b07713cb351131b740dc7f1992908",
            "a row from before the version field must keep its hash"
        );
        row.v = 1;
        assert_eq!(
            chain_hash(GENESIS, &row),
            "1d30faa8b2b529fda0ddf6a806454b157eb9e4b6e29fd6f99fc7db85e07b2ee6",
            "a versioned row must cover its version"
        );
        row.caller = Some("alpha".to_owned());
        assert_eq!(
            chain_hash(GENESIS, &row),
            "42fa8e6e7fe3513207f23b9ab2a34d259f4e90d612ad8666142ff9fcecc1a980",
            "a row with a caller must cover its caller"
        );
        let line = serde_json::to_string(&row).expect("row");
        assert!(line.contains(r#""caller":"alpha""#), "{line}");
        row.caller = None;
        let without = serde_json::to_string(&row).expect("row");
        assert!(!without.contains("caller"), "{without}");
        let stored: LedgerRow = serde_json::from_str(&without).expect("a row without a caller");
        assert_eq!(stored.caller, None);
    }

    #[test]
    fn a_write_lands_at_the_end_on_a_handle_that_is_not_in_append_mode() {
        let scratch = ScratchDir::new("ledger-write-position");
        let path = scratch.join("calls.jsonl");
        std::fs::write(&path, b"first\n").expect("seed");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("open without append");
        append_and_sync(&file, b"second\n", WriteFault::None).expect("write");
        assert_eq!(std::fs::read(&path).expect("read"), b"first\nsecond\n");
    }

    #[test]
    fn a_partial_final_line_is_removed_on_open() {
        let scratch = ScratchDir::new("ledger-trim");
        let path = scratch.join("calls.jsonl");
        write_rows(&path, 1);
        let complete = std::fs::metadata(&path).expect("stat").len();
        append_raw(&path, b"{\"seq\":2");
        let ledger = Ledger::open(&path).expect("reopen past a partial tail");
        assert_eq!(ledger.totals().expect("totals").calls, 1);
        assert_eq!(
            std::fs::metadata(&path).expect("stat").len(),
            complete,
            "the partial line must be gone"
        );
        drop(ledger);
    }

    #[test]
    fn an_oversized_line_is_refused() {
        let scratch = ScratchDir::new("ledger-longline");
        let path = scratch.join("calls.jsonl");
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("open");
        file.write_all(&vec![b'a'; MAX_LINE_BYTES + 1])
            .expect("write");
        file.write_all(b"\n").expect("newline");
        drop(file);
        assert!(
            Ledger::open(&path).is_err(),
            "an oversized line must be refused"
        );
    }

    #[test]
    fn an_unterminated_valid_final_row_is_kept_and_terminated() {
        let scratch = ScratchDir::new("ledger-unterminated");
        let path = scratch.join("calls.jsonl");
        write_rows(&path, 2);
        let bytes = std::fs::read(&path).expect("read");
        let trimmed = bytes.strip_suffix(b"\n").expect("newline");
        std::fs::write(&path, trimmed).expect("drop the final newline");

        let ledger = Ledger::open(&path).expect("reopen past an unterminated row");
        assert_eq!(
            ledger.totals().expect("totals").calls,
            2,
            "a row that hashes correctly must be kept, not dropped"
        );
        ledger.append(record()).expect("append after repair");
        drop(ledger);

        let repaired = std::fs::read(&path).expect("read back");
        assert!(
            repaired.ends_with(b"\n"),
            "the kept row must end in a newline"
        );
        assert_eq!(verify(&path).expect("chain still valid"), 3);
    }

    #[test]
    fn an_unterminated_first_row_is_kept_on_open() {
        let scratch = ScratchDir::new("ledger-unterminated-first");
        let path = scratch.join("calls.jsonl");
        let row = row_with(1, GENESIS, 1);
        std::fs::write(&path, serde_json::to_string(&row).expect("row")).expect("write");
        assert_eq!(Ledger::inspect(&path).state, LedgerState::RepairableTail);
        let ledger =
            Ledger::open(&path).expect("a crash on the first write must not block a start");
        assert_eq!(ledger.totals().expect("totals").calls, 1);
        drop(ledger);
        assert_eq!(verify(&path).expect("chain verifies"), 1);
    }

    #[test]
    fn a_newer_ledger_version_is_refused_by_name() {
        let scratch = ScratchDir::new("ledger-newer-version");
        let path = scratch.join("calls.jsonl");
        std::fs::write(&path, line_of(&row_with(1, GENESIS, 2))).expect("write the row");
        let error = match Ledger::open(&path) {
            Ok(_) => panic!("a newer version must be refused"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("version 2"),
            "the refusal must name the version: {error}"
        );
    }

    #[test]
    fn a_partial_final_line_does_not_block_reopening() {
        let scratch = ScratchDir::new("ledger-partial");
        let path = scratch.join("calls.jsonl");
        write_rows(&path, 1);
        append_raw(&path, b"{\"seq\":2,\"ts_unix\":");

        let ledger = Ledger::open(&path).expect("reopen past a partial tail");
        assert_eq!(ledger.totals().expect("totals").calls, 1);
        ledger.append(record()).expect("append after repair");
        drop(ledger);

        let ledger = Ledger::open(&path).expect("second reopen after a repaired tail");
        assert_eq!(ledger.totals().expect("totals").calls, 2);
        assert_eq!(verify(&path).expect("chain still valid"), 2);
        drop(ledger);
    }

    #[test]
    fn every_stored_status_is_classified_by_one_rule() {
        use crate::ledger::CallStatus;
        assert!(!CallStatus::is_error_text(&CallStatus::Ok.to_string()));
        assert!(!CallStatus::is_error_text(&CallStatus::Cache.to_string()));
        for code in crate::error::ERROR_CODES {
            assert!(
                CallStatus::is_error_text(&CallStatus::Error(code).to_string()),
                "{code}"
            );
        }
        for bookkeeping in ["error:ownserp.abandoned", "error:ownserp.rows_lost"] {
            assert!(CallStatus::is_error_text(bookkeeping), "{bookkeeping}");
        }
        assert!(!CallStatus::is_error_text("error:"));
        assert!(!CallStatus::is_error_text("errors"));
    }
}
