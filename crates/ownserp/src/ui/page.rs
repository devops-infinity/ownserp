use std::path::Path;

use clap::builder::styling::{AnsiColor, Style};

use super::text::{clean, columns, padding, wrap};

const PROSE_LIMIT: usize = 100;
const LEAST_COLUMN: usize = 24;
const LARGEST_VALUE_PADDING: usize = 40;
const GAP: &str = "  ";

pub(super) const BOLD: Style = Style::new().bold();
pub(super) const GREEN: Style = AnsiColor::Green.on_default();
pub(super) const YELLOW: Style = AnsiColor::Yellow.on_default();
pub(super) const BOLD_RED: Style = AnsiColor::Red.on_default().bold();

pub(super) fn styled(style: Style, text: &str) -> String {
    format!("{style}{text}{style:#}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Ok,
    Warning,
    Failed,
    NotRun,
}

impl Status {
    const ALL: [Self; 4] = [Self::Ok, Self::Warning, Self::Failed, Self::NotRun];

    const fn word(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Failed => "failed",
            Self::NotRun => "not run",
        }
    }

    fn shown(self) -> String {
        match self {
            Self::Ok => styled(GREEN, self.word()),
            Self::Warning => styled(YELLOW, self.word()),
            Self::Failed => styled(BOLD_RED, self.word()),
            Self::NotRun => self.word().to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Check {
    pub status: Status,
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Problem {
    pub what: String,
    pub file: String,
    pub causes: Vec<String>,
    pub tried: Vec<String>,
    pub fix: String,
    pub commands: Vec<String>,
    pub code: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Section {
    pub heading: &'static str,
    pub checks: Vec<Check>,
    pub note: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Report {
    pub title: String,
    pub sections: Vec<Section>,
    pub not_run: Vec<String>,
    pub not_run_reason: String,
    pub problems: Vec<(Status, Problem)>,
    pub result: Status,
}

#[derive(Debug, Clone)]
pub(crate) struct Row {
    label: String,
    value: String,
    source: String,
    is_exact: bool,
}

impl Row {
    pub(crate) fn new(label: &str, value: &str) -> Self {
        Self {
            label: clean(label),
            value: clean(value),
            source: String::new(),
            is_exact: false,
        }
    }

    pub(crate) fn exact(label: &str, value: &str) -> Self {
        Self {
            is_exact: true,
            ..Self::new(label, value)
        }
    }

    pub(crate) fn path(label: &str, path: &Path) -> Self {
        Self::exact(label, &path.display().to_string())
    }

    pub(crate) fn with_source(mut self, source: &str) -> Self {
        self.source = clean(source);
        self
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Page {
    text: String,
    width: Option<usize>,
}

impl Page {
    pub(crate) const fn new(width: Option<usize>) -> Self {
        Self {
            text: String::new(),
            width,
        }
    }

    pub(crate) fn finish(self) -> String {
        self.text
    }

    pub(crate) fn heading(&mut self, words: &str) {
        self.blank();
        self.line(&styled(BOLD, &format!("{}:", clean(words))));
    }

    pub(crate) fn sentence(&mut self, words: &str) {
        self.hang("", 0, 0, &clean(words), self.prose());
    }

    pub(crate) fn command(&mut self, indent: usize, command: &str) {
        self.line(&format!("{}{}", " ".repeat(indent), clean(command)));
    }

    pub(crate) fn change(&mut self, words: &str, details: Vec<Row>) {
        self.sentence(words);
        for row in details {
            self.narrow_row(&row, GAP.len());
        }
    }

    pub(crate) fn report(&mut self, report: &Report) {
        let checks = || report.sections.iter().flat_map(|section| &section.checks);
        let statuses: Vec<Status> = checks()
            .map(|check| check.status)
            .chain(report.not_run.iter().map(|_| Status::NotRun))
            .collect();
        let counts = counted(&statuses);
        let title = format!("{}: {counts}", clean(&report.title));
        for line in wrap(&title, self.width, self.width) {
            self.line(&styled(BOLD, &line));
        }
        let name_width = checks()
            .map(|check| columns(&clean(&check.name)))
            .max()
            .unwrap_or_default();
        for section in &report.sections {
            if section.checks.is_empty() && section.note.is_empty() {
                continue;
            }
            self.heading(section.heading);
            for check in &section.checks {
                self.check(check, name_width);
            }
            if !section.note.is_empty() {
                let indent = GAP.len();
                self.hang(GAP, indent, indent, &clean(&section.note), self.prose());
            }
        }
        if !report.not_run.is_empty() {
            self.blank();
            self.sentence(&format!(
                "Not run, because {}: {}.",
                report.not_run_reason,
                report.not_run.join(", ")
            ));
        }
        self.problems(&report.problems);
        self.blank();
        self.result(report.result, &format!("{counts}."));
    }

    fn check(&mut self, check: &Check, name_width: usize) {
        let status_width = columns(Status::Warning.word());
        let name = clean(&check.name);
        let lead = format!(
            "{GAP}{}{}{GAP}{name}",
            check.status.shown(),
            padding(check.status.word(), status_width)
        );
        let value = clean(&check.value);
        let column = status_width + name_width + 3 * GAP.len();
        if value.is_empty() {
            self.line(&lead);
        } else if self.is_narrow(column) {
            self.line(&lead);
            self.hang("    ", 4, 4, &value, self.width);
        } else {
            let prefix = format!("{lead}{}{GAP}", padding(&name, name_width));
            self.hang(&prefix, column, column, &value, self.width);
        }
    }

    fn problems(&mut self, problems: &[(Status, Problem)]) {
        if problems.is_empty() {
            return;
        }
        self.heading("Problems");
        let mut ordered: Vec<&(Status, Problem)> = problems.iter().collect();
        ordered.sort_by_key(|(status, _)| *status == Status::Failed);
        for (index, (status, problem)) in ordered.into_iter().enumerate() {
            if index > 0 {
                self.blank();
            }
            let number = format!("{GAP}{}. ", index + 1);
            let indent = columns(&number);
            let prefix = format!("{number}{}: ", status.shown());
            let lead = indent + columns(status.word()) + 2;
            self.hang(&prefix, lead, indent, &clean(&problem.what), self.prose());
            self.parts(problem, indent);
        }
    }

    pub(crate) fn result(&mut self, status: Status, words: &str) {
        let label = "Result:";
        let prefix = format!("{} {}. ", styled(BOLD, label), status.shown());
        let lead = columns(label) + columns(status.word()) + 3;
        self.hang(&prefix, lead, 0, &clean(words), self.prose());
    }

    pub(crate) fn error(&mut self, problem: &Problem) {
        let prefix = format!("{} ", styled(BOLD_RED, "error:"));
        self.hang(&prefix, 7, 2, &clean(&problem.what), self.prose());
        self.parts(problem, 2);
    }

    fn parts(&mut self, problem: &Problem, indent: usize) {
        self.part("file", &problem.file, indent, None);
        self.list_part("cause", &problem.causes, indent);
        self.list_part("tried", &problem.tried, indent);
        self.part("fix", &problem.fix, indent, self.prose());
        for command in &problem.commands {
            self.command(indent + 2, command);
        }
        self.part("code", &problem.code, indent, None);
    }

    fn list_part(&mut self, label: &str, entries: &[String], indent: usize) {
        let mut entries = entries.iter().filter(|entry| !entry.trim().is_empty());
        if let Some(first) = entries.next() {
            self.part(label, first, indent, self.prose());
        }
        let hanging = indent + columns(label) + 2;
        for entry in entries {
            let prefix = " ".repeat(hanging);
            self.hang(&prefix, hanging, hanging, &clean(entry), self.prose());
        }
    }

    fn part(&mut self, label: &str, words: &str, indent: usize, limit: Option<usize>) {
        let words = clean(words);
        if !words.trim().is_empty() {
            let prefix = format!("{}{label}: ", " ".repeat(indent));
            let hanging = columns(&prefix);
            self.hang(&prefix, hanging, hanging, &words, limit);
        }
    }

    pub(crate) fn record(&mut self, sections: &[(&str, Vec<Row>)]) {
        for (heading, rows) in sections {
            let mut indent = 0;
            if !heading.is_empty() {
                self.heading(heading);
                indent = GAP.len();
            }
            self.rows(rows, indent);
        }
    }

    fn rows(&mut self, rows: &[Row], indent: usize) {
        let longest =
            |measure: fn(&Row) -> usize| rows.iter().map(measure).max().unwrap_or_default();
        let source_width = longest(|row| columns(&row.source));
        let after = if source_width == 0 {
            0
        } else {
            source_width + GAP.len()
        };
        let column = indent + longest(|row| columns(&row.label)) + 1 + GAP.len();
        if self.is_narrow(column + after) {
            for row in rows {
                self.narrow_row(row, indent);
            }
            return;
        }
        let room = self.width.map(|width| width.saturating_sub(column + after));
        let value_width = longest(|row| columns(&row.value))
            .min(LARGEST_VALUE_PADDING)
            .min(room.unwrap_or(LARGEST_VALUE_PADDING));
        for row in rows {
            let label = format!("{}{}:", " ".repeat(indent), row.label);
            let mut lead = format!("{label}{}", padding(&label, column));
            let mut lines = wrap(&row.value, room, room);
            if row.is_exact {
                lines = vec![row.value.clone()];
            }
            if !row.source.is_empty() {
                let last = lines.pop().unwrap_or_default();
                if room.is_some_and(|room| columns(&last) > room) {
                    lines.extend([last, row.source.clone()]);
                } else {
                    let pad = padding(&last, value_width);
                    lines.push(format!("{last}{pad}{GAP}{}", row.source));
                }
            }
            for line in lines {
                self.line(format!("{lead}{line}").trim_end());
                lead = " ".repeat(column);
            }
        }
    }

    fn narrow_row(&mut self, row: &Row, indent: usize) {
        let prefix = format!("{}{}: ", " ".repeat(indent), row.label);
        let limit = self.width.filter(|_| !row.is_exact);
        self.hang(&prefix, columns(&prefix), indent + 4, &row.value, limit);
        if !row.source.is_empty() {
            self.line(&format!("{}source: {}", " ".repeat(indent + 4), row.source));
        }
    }

    pub(crate) fn table(&mut self, indent: usize, header: &[&str], rows: &[Vec<String>]) {
        let mut widths: Vec<usize> = header.iter().map(|cell| columns(cell)).collect();
        for row in rows {
            for (index, cell) in row.iter().enumerate() {
                let found = columns(&clean(cell));
                match widths.get_mut(index) {
                    Some(widest) => *widest = found.max(*widest),
                    None => widths.push(found),
                }
            }
        }
        let gaps = GAP.len() * widths.len().saturating_sub(1);
        let column = indent + gaps + widths.iter().rev().skip(1).sum::<usize>();
        if self.is_narrow(column) {
            for row in rows {
                self.stacked(indent, header, row);
            }
            return;
        }
        if !header.is_empty() {
            let cells: Vec<String> = header.iter().map(|cell| (*cell).to_owned()).collect();
            self.columns_line(indent, &cells, &widths, column, true);
        }
        for row in rows {
            self.columns_line(indent, row, &widths, column, false);
        }
    }

    fn columns_line(
        &mut self,
        indent: usize,
        cells: &[String],
        widths: &[usize],
        column: usize,
        is_header: bool,
    ) {
        let mut prefix = " ".repeat(indent);
        let Some((last, leading)) = cells.split_last() else {
            return;
        };
        for (cell, width) in leading.iter().zip(widths) {
            let cell = clean(cell);
            let pad = padding(&cell, *width);
            let shown = if is_header { styled(BOLD, &cell) } else { cell };
            prefix.push_str(&format!("{shown}{pad}{GAP}"));
        }
        if is_header {
            self.line(&format!("{prefix}{}", styled(BOLD, last)));
        } else {
            self.hang(&prefix, column, column, &clean(last), self.width);
        }
    }

    fn stacked(&mut self, indent: usize, header: &[&str], row: &[String]) {
        for (index, cell) in row.iter().enumerate() {
            let cell = clean(cell);
            if index == 0 {
                self.line(&format!("{}{cell}", " ".repeat(indent)));
                continue;
            }
            let label = header
                .get(index)
                .map(|label| format!("{}: ", label.to_lowercase()))
                .unwrap_or_default();
            let prefix = format!("{}{label}", " ".repeat(indent + 2));
            self.hang(&prefix, columns(&prefix), indent + 4, &cell, self.width);
        }
    }

    fn hang(
        &mut self,
        prefix: &str,
        prefix_width: usize,
        hanging: usize,
        words: &str,
        limit: Option<usize>,
    ) {
        let room = |used: usize| limit.map(|limit| limit.saturating_sub(used));
        let mut lead = prefix.to_owned();
        for line in wrap(words, room(prefix_width), room(hanging)) {
            self.line(format!("{lead}{line}").trim_end());
            lead = " ".repeat(hanging);
        }
    }

    fn prose(&self) -> Option<usize> {
        self.width.map(|width| width.min(PROSE_LIMIT))
    }

    fn is_narrow(&self, used: usize) -> bool {
        self.width.is_some_and(|width| width < used + LEAST_COLUMN)
    }

    pub(crate) fn blank(&mut self) {
        if !self.text.is_empty() {
            self.text.push('\n');
        }
    }

    fn line(&mut self, line: &str) {
        self.text.push_str(line);
        self.text.push('\n');
    }
}

fn counted(statuses: &[Status]) -> String {
    Status::ALL
        .into_iter()
        .filter_map(|status| {
            let count = statuses.iter().filter(|found| **found == status).count();
            (count > 0).then(|| format!("{count} {}", status.word()))
        })
        .collect::<Vec<_>>()
        .join(", ")
}
