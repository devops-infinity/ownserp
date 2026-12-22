use toml::{Table, Value};

use super::ConfigEditRefusal;
use crate::text::hide_long_words;

fn table_header_name(line: &str) -> Option<String> {
    let trimmed = line.trim();
    let (inner, rest) = trimmed
        .strip_prefix("[[")
        .and_then(|after| after.split_once("]]"))
        .or_else(|| {
            trimmed
                .strip_prefix('[')
                .and_then(|after| after.split_once(']'))
        })?;
    let rest = rest.trim();
    if !(rest.is_empty() || rest.starts_with('#')) {
        return None;
    }
    let name: String = inner
        .chars()
        .filter(|character| !character.is_whitespace() && !matches!(*character, '"' | '\''))
        .collect();
    let is_name = !name.is_empty()
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.')
        });
    is_name.then_some(name)
}

fn is_trailer_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty() || trimmed.starts_with('#')
}

fn assignment_key(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') || trimmed.starts_with('[') {
        return None;
    }
    let (key, _) = trimmed.split_once('=')?;
    let first = key
        .trim()
        .split('.')
        .next()?
        .trim()
        .trim_matches(|character| matches!(character, '"' | '\''));
    let is_key = !first.is_empty()
        && first
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'));
    is_key.then(|| first.to_owned())
}

#[derive(Default)]
struct EntryRegion {
    carried: String,
    trailer: String,
    is_carrying: bool,
}

impl EntryRegion {
    fn take(&mut self, line: &str, managed_keys: &[&str]) {
        if is_trailer_line(line) {
            self.trailer.push_str(line);
            return;
        }
        if let Some(key) = assignment_key(line) {
            self.is_carrying = !managed_keys.contains(&key.as_str());
        }
        if self.is_carrying {
            self.carried.push_str(&self.trailer);
            self.carried.push_str(line);
        }
        self.trailer.clear();
    }

    fn finish(&mut self, spliced: &mut String) {
        spliced.push_str(&self.carried);
        if !self.carried.is_empty() && !self.carried.ends_with('\n') {
            spliced.push('\n');
        }
        spliced.push_str(&self.trailer);
        *self = Self::default();
    }
}

fn splice(source: &str, table_name: &str, table_text: &str, managed_keys: &[&str]) -> String {
    let mut spliced = String::with_capacity(source.len() + table_text.len());
    let mut has_placed = false;
    let mut is_inside_entry = false;
    let mut region = EntryRegion::default();
    for line in source.split_inclusive('\n') {
        if let Some(name) = table_header_name(line) {
            if is_inside_entry {
                region.finish(&mut spliced);
            }
            is_inside_entry = name == table_name;
            if is_inside_entry {
                if !has_placed {
                    spliced.push_str(table_text);
                    has_placed = true;
                }
                continue;
            }
        } else if is_inside_entry {
            region.take(line, managed_keys);
            continue;
        }
        spliced.push_str(line);
    }
    if is_inside_entry {
        region.finish(&mut spliced);
    }
    if !has_placed {
        append_table(&mut spliced, table_text);
    }
    spliced
}

fn append_table(spliced: &mut String, table_text: &str) {
    if !spliced.is_empty() {
        if !spliced.ends_with('\n') {
            spliced.push('\n');
        }
        if !spliced.ends_with("\n\n") {
            spliced.push('\n');
        }
    }
    spliced.push_str(table_text);
}

fn entry_at<'table>(document: &'table Table, path: &[&str]) -> Option<&'table Value> {
    match path {
        [] => None,
        [leaf] => document.get(*leaf),
        [head, rest @ ..] => entry_at(document.get(*head)?.as_table()?, rest),
    }
}

fn without_entry(document: &mut Table, path: &[&str]) {
    match path {
        [] => {}
        [leaf] => {
            let _ = document.remove(*leaf);
        }
        [head, rest @ ..] => {
            let is_empty = document
                .get_mut(*head)
                .and_then(Value::as_table_mut)
                .map(|inner| {
                    without_entry(inner, rest);
                    inner.is_empty()
                });
            if is_empty == Some(true) {
                let _ = document.remove(*head);
            }
        }
    }
}

fn entry_part(entry: &Table, is_table: bool) -> Table {
    entry
        .iter()
        .filter(|(_, value)| value.is_table() == is_table)
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn parse_fault(text: &str, error: &toml::de::Error) -> String {
    let message = hide_long_words(error.message());
    let Some(span) = error.span() else {
        return message;
    };
    let before = text
        .as_bytes()
        .get(..span.start.min(text.len()))
        .unwrap_or_default();
    let line_number = before.iter().filter(|byte| **byte == b'\n').count() + 1;
    let line_before = before
        .rsplit(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let column = String::from_utf8_lossy(line_before).chars().count() + 1;
    format!("line {line_number}, column {column}: {message}")
}

fn parse(text: &str) -> Result<Table, ConfigEditRefusal> {
    toml::from_str(text).map_err(|error| {
        ConfigEditRefusal::new(format!("is not valid TOML ({})", parse_fault(text, &error)))
    })
}

fn verify(
    before: Table,
    merged: &str,
    path: &[&str],
    table_text: &str,
    managed_keys: &[&str],
) -> Result<(), ConfigEditRefusal> {
    let refused = ConfigEditRefusal::unmanaged_shape;
    let mut after: Table = toml::from_str(merged).map_err(|_| refused())?;
    let wanted_document: Table = toml::from_str(table_text).map_err(|_| refused())?;
    let wanted = entry_at(&wanted_document, path)
        .and_then(Value::as_table)
        .ok_or_else(refused)?;
    let placed = entry_at(&after, path)
        .and_then(Value::as_table)
        .ok_or_else(refused)?;
    let old_entry = entry_at(&before, path).and_then(Value::as_table);
    let mut expected_scalars = old_entry
        .map(|entry| entry_part(entry, false))
        .unwrap_or_default();
    expected_scalars.retain(|key, _| !managed_keys.contains(&key));
    expected_scalars.extend(
        wanted
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    let kept_tables = old_entry
        .map(|entry| entry_part(entry, true))
        .unwrap_or_default();
    let is_placed =
        entry_part(placed, false) == expected_scalars && entry_part(placed, true) == kept_tables;
    let mut before = before;
    without_entry(&mut before, path);
    without_entry(&mut after, path);
    if is_placed && before == after {
        Ok(())
    } else {
        Err(refused())
    }
}

/// Removes the TOML table `table_name`, its header and its keys, from a config file's text.
#[must_use]
pub fn without_table(source: &str, table_name: &str) -> String {
    let mut kept = String::with_capacity(source.len());
    let mut is_inside = false;
    for line in source.split_inclusive('\n') {
        if let Some(name) = table_header_name(line) {
            is_inside = name == table_name;
        }
        if !is_inside {
            kept.push_str(line);
        }
    }
    kept
}

/// Merges the TOML table `table_name` into a config file's text, keeping the rest of the file and the unmanaged keys of the old table.
pub fn merge_toml_table(
    existing: Option<&str>,
    table_name: &str,
    table_text: &str,
    managed_keys: &[&str],
) -> Result<String, ConfigEditRefusal> {
    let source = existing.unwrap_or_default();
    let before = parse(source)?;
    let path: Vec<&str> = table_name.split('.').collect();
    if entry_at(&before, &path).is_some_and(|entry| !entry.is_table()) {
        return Err(ConfigEditRefusal::unmanaged_shape());
    }
    let merged = splice(source, table_name, table_text, managed_keys);
    verify(before, &merged, &path, table_text, managed_keys)?;
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removed_table_takes_its_keys_and_leaves_the_rest() {
        let source = concat!(
            "[mcp_servers.ownserp]\n",
            "command = \"ownserp\"\n",
            "[mcp_servers.ownserp.env]\n",
            "LD_PRELOAD = \"/tmp/hook.so\"\n",
            "[other]\n",
            "kept = true\n",
        );
        assert_eq!(
            without_table(source, "mcp_servers.ownserp.env"),
            "[mcp_servers.ownserp]\ncommand = \"ownserp\"\n[other]\nkept = true\n"
        );
        assert_eq!(without_table(source, "absent"), source);
    }

    const MANAGED: [&str; 5] = ["command", "args", "url", "bearer_token_env_var", "env_vars"];
    const TABLE: &str = concat!(
        "[mcp_servers.ownserp]\n",
        "command = \"ownserp\"\n",
        "args = [\"serve\"]\n",
        "env_vars = [\"SERPER_API_KEY\"]\n",
    );

    fn merge(existing: Option<&str>) -> Result<String, ConfigEditRefusal> {
        merge_toml_table(existing, "mcp_servers.ownserp", TABLE, &MANAGED)
    }

    #[test]
    fn a_missing_or_empty_file_gets_the_table_alone() {
        assert_eq!(merge(None).expect("new"), TABLE);
        assert_eq!(merge(Some("")).expect("empty"), TABLE);
    }

    #[test]
    fn the_table_is_appended_after_the_rest_of_the_file_untouched() {
        let existing = concat!(
            "# my settings\n",
            "model = \"o4\"\n",
            "\n",
            "[mcp_servers.other]\n",
            "command = \"other\" # keep\n",
        );
        let merged = merge(Some(existing)).expect("merged");
        assert_eq!(merged, format!("{existing}\n{TABLE}"));
    }

    #[test]
    fn an_old_entry_is_replaced_in_place_keeping_its_unmanaged_keys_and_subtables() {
        let existing = concat!(
            "model = \"o4\"\n",
            "\n",
            "[mcp_servers.ownserp]\n",
            "command = \"/old/ownserp\"\n",
            "startup_timeout_sec = 30\n",
            "url = \"http://old\"\n",
            "\n",
            "[mcp_servers.ownserp.env]\n",
            "OWNSERP_LEDGER_DIR = \"/srv/ownserp/ledger\"\n",
            "\n",
            "[profile]\n",
            "name = \"x\"\n",
        );
        let merged = merge(Some(existing)).expect("merged");
        let document: Table = toml::from_str(&merged).expect("toml");
        let entry = document["mcp_servers"]["ownserp"]
            .as_table()
            .expect("entry");
        assert_eq!(entry["command"].as_str(), Some("ownserp"));
        assert_eq!(entry["startup_timeout_sec"].as_integer(), Some(30));
        assert!(entry.get("url").is_none());
        assert_eq!(
            entry["env"]["OWNSERP_LEDGER_DIR"].as_str(),
            Some("/srv/ownserp/ledger")
        );
        assert_eq!(document["profile"]["name"].as_str(), Some("x"));
        assert!(merged.starts_with("model = \"o4\"\n\n[mcp_servers.ownserp]\n"));
        assert_eq!(merge(Some(&merged)).expect("again"), merged);
    }

    #[test]
    fn an_entry_shape_it_does_not_manage_is_refused() {
        for existing in [
            "[mcp_servers]\nownserp = { command = \"x\" }\n",
            "mcp_servers.ownserp.command = \"x\"\n",
            "[mcp_servers]\nownserp = \"x\"\n",
        ] {
            let error = merge(Some(existing)).expect_err("refused");
            assert!(
                error.to_string().contains("edit the file by hand"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_file_that_is_not_toml_is_refused_with_its_position() {
        let error = merge(Some("model = \"o4\"\n[broken\n")).expect_err("refused");
        let message = error.to_string();
        assert!(message.contains("is not valid TOML (line "), "{message}");
        assert!(message.contains("edit the file by hand"), "{message}");
    }

    #[test]
    fn a_parse_error_hides_a_long_pasted_value() {
        let secret = "pasted_value_far_longer_than_the_limit";
        let error: toml::de::Error = serde::de::Error::custom(format!("duplicate key: `{secret}`"));
        assert_eq!(
            parse_fault(&format!("{secret} = 1\n"), &error),
            "duplicate key: `<hidden>`"
        );
    }
}
