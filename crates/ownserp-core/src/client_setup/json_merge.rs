use serde_json::{Map, Value};

use super::ConfigEditRefusal;

struct Member {
    key: String,
    key_start: usize,
    value_start: usize,
    value_end: usize,
}

struct ObjectScan {
    members: Vec<Member>,
    open: usize,
    close: usize,
}

fn malformed() -> ConfigEditRefusal {
    ConfigEditRefusal::new("is not JSON this command can edit".to_owned())
}

fn skip_whitespace(bytes: &[u8], mut position: usize) -> usize {
    while bytes
        .get(position)
        .is_some_and(|byte| byte.is_ascii_whitespace())
    {
        position += 1;
    }
    position
}

fn string_end(bytes: &[u8], open_quote: usize) -> Option<usize> {
    let mut position = open_quote + 1;
    while let Some(&byte) = bytes.get(position) {
        match byte {
            b'\\' => position += 2,
            b'"' => return Some(position + 1),
            _ => position += 1,
        }
    }
    None
}

fn container_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0_usize;
    let mut position = start;
    while let Some(&byte) = bytes.get(position) {
        match byte {
            b'"' => {
                position = string_end(bytes, position)?;
                continue;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(position + 1);
                }
            }
            _ => {}
        }
        position += 1;
    }
    None
}

fn scalar_end(bytes: &[u8], start: usize) -> usize {
    let mut position = start;
    while bytes
        .get(position)
        .is_some_and(|byte| !matches!(byte, b',' | b'}' | b']') && !byte.is_ascii_whitespace())
    {
        position += 1;
    }
    position
}

fn value_end(bytes: &[u8], start: usize) -> Option<usize> {
    match *bytes.get(start)? {
        b'"' => string_end(bytes, start),
        b'{' | b'[' => container_end(bytes, start),
        _ => Some(scalar_end(bytes, start)),
    }
}

fn scan_member(text: &str, key_start: usize) -> Result<Member, ConfigEditRefusal> {
    let bytes = text.as_bytes();
    let key_end = string_end(bytes, key_start).ok_or_else(malformed)?;
    let key_text = text.get(key_start..key_end).ok_or_else(malformed)?;
    let key: String = serde_json::from_str(key_text).map_err(|_| malformed())?;
    let colon = skip_whitespace(bytes, key_end);
    if bytes.get(colon) != Some(&b':') {
        return Err(malformed());
    }
    let value_start = skip_whitespace(bytes, colon + 1);
    let value_end = value_end(bytes, value_start).ok_or_else(malformed)?;
    Ok(Member {
        key,
        key_start,
        value_start,
        value_end,
    })
}

fn scan_object(text: &str, open: usize) -> Result<ObjectScan, ConfigEditRefusal> {
    let bytes = text.as_bytes();
    let mut members = Vec::new();
    let mut position = skip_whitespace(bytes, open + 1);
    loop {
        match bytes.get(position) {
            Some(b'}') => {
                return Ok(ObjectScan {
                    members,
                    open,
                    close: position,
                });
            }
            Some(b'"') => {}
            _ => return Err(malformed()),
        }
        let member = scan_member(text, position)?;
        position = skip_whitespace(bytes, member.value_end);
        members.push(member);
        match bytes.get(position) {
            Some(b',') => position = skip_whitespace(bytes, position + 1),
            Some(b'}') => {}
            _ => return Err(malformed()),
        }
    }
}

fn replace_range(
    text: &str,
    start: usize,
    end: usize,
    replacement: &str,
) -> Result<String, ConfigEditRefusal> {
    let head = text.get(..start).ok_or_else(malformed)?;
    let tail = text.get(end..).ok_or_else(malformed)?;
    Ok(format!("{head}{replacement}{tail}"))
}

fn line_start(text: &str, position: usize) -> Option<usize> {
    let before = text.get(..position)?;
    Some(before.rfind('\n').map_or(0, |newline| newline + 1))
}

fn line_indent(text: &str, position: usize) -> Option<String> {
    let prefix = text.get(line_start(text, position)?..position)?;
    prefix
        .chars()
        .all(|character| matches!(character, ' ' | '\t'))
        .then(|| prefix.to_owned())
}

fn leading_whitespace(text: &str, position: usize) -> String {
    line_start(text, position)
        .and_then(|start| text.get(start..position))
        .unwrap_or_default()
        .chars()
        .take_while(|character| matches!(character, ' ' | '\t'))
        .collect()
}

fn render(value: &Value, indent: Option<&str>) -> String {
    match indent {
        None => value.to_string(),
        Some(indent) => serde_json::to_string_pretty(value)
            .unwrap_or_default()
            .replace('\n', &format!("\n{indent}")),
    }
}

fn named_member(key: &str, value: &Value, indent: Option<&str>) -> String {
    format!(
        "{}: {}",
        Value::String(key.to_owned()),
        render(value, indent)
    )
}

fn insert_member(
    text: &str,
    scan: &ObjectScan,
    key: &str,
    value: &Value,
) -> Result<String, ConfigEditRefusal> {
    match (scan.members.first(), scan.members.last()) {
        (Some(first), Some(last)) => {
            let indent = line_indent(text, first.key_start);
            let member = named_member(key, value, indent.as_deref());
            let separator = indent.map_or_else(|| ", ".to_owned(), |indent| format!(",\n{indent}"));
            replace_range(
                text,
                last.value_end,
                last.value_end,
                &format!("{separator}{member}"),
            )
        }
        _ => {
            let base = leading_whitespace(text, scan.open);
            let inner = format!("{base}  ");
            let member = named_member(key, value, Some(&inner));
            replace_range(
                text,
                scan.open + 1,
                scan.close,
                &format!("\n{inner}{member}\n{base}"),
            )
        }
    }
}

fn replace_member_value(
    text: &str,
    member: &Member,
    entry: &Value,
) -> Result<String, ConfigEditRefusal> {
    let current = text
        .get(member.value_start..member.value_end)
        .ok_or_else(malformed)?;
    if serde_json::from_str::<Value>(current).is_ok_and(|current| current == *entry) {
        return Ok(text.to_owned());
    }
    let indent = line_indent(text, member.key_start);
    replace_range(
        text,
        member.value_start,
        member.value_end,
        &render(entry, indent.as_deref()),
    )
}

fn place_entry(
    text: &str,
    servers_key: &str,
    name: &str,
    entry: &Value,
) -> Result<String, ConfigEditRefusal> {
    let open = text.find('{').ok_or_else(malformed)?;
    let top = scan_object(text, open)?;
    let Some(servers_member) = top.members.iter().find(|member| member.key == servers_key) else {
        let mut servers = Map::new();
        servers.insert(name.to_owned(), entry.clone());
        return insert_member(text, &top, servers_key, &Value::Object(servers));
    };
    let servers = scan_object(text, servers_member.value_start)?;
    match servers.members.iter().find(|member| member.key == name) {
        Some(member) => replace_member_value(text, member, entry),
        None => insert_member(text, &servers, name, entry),
    }
}

fn without_entry(mut document: Value, servers_key: &str, name: &str) -> Value {
    let is_empty = document
        .get_mut(servers_key)
        .and_then(Value::as_object_mut)
        .map(|servers| {
            let _ = servers.remove(name);
            servers.is_empty()
        });
    if is_empty == Some(true)
        && let Some(object) = document.as_object_mut()
    {
        let _ = object.remove(servers_key);
    }
    document
}

fn fresh_file(servers_key: &str, name: &str, entry: &Value) -> String {
    let mut servers = Map::new();
    servers.insert(name.to_owned(), entry.clone());
    let mut document = Map::new();
    document.insert(servers_key.to_owned(), Value::Object(servers));
    let mut text = serde_json::to_string_pretty(&Value::Object(document)).unwrap_or_default();
    text.push('\n');
    text
}

/// The entry named `name` under `servers_key` in a JSON config file's text, when the file holds one.
pub fn json_server_entry(
    existing: &str,
    servers_key: &str,
    name: &str,
) -> Result<Option<Value>, ConfigEditRefusal> {
    if existing.trim().is_empty() {
        return Ok(None);
    }
    let document: Value = serde_json::from_str(existing)
        .map_err(|error| ConfigEditRefusal::new(format!("is not valid JSON ({error})")))?;
    let Some(object) = document.as_object() else {
        return Err(ConfigEditRefusal::new("is not a JSON object".to_owned()));
    };
    let servers = match object.get(servers_key) {
        None => return Ok(None),
        Some(Value::Object(servers)) => servers,
        Some(_) => {
            return Err(ConfigEditRefusal::new(format!(
                "holds a {servers_key} value that is not an object"
            )));
        }
    };
    match servers.get(name) {
        None => Ok(None),
        Some(entry) if entry.is_object() => Ok(Some(entry.clone())),
        Some(_) => Err(ConfigEditRefusal::unmanaged_shape()),
    }
}

/// Merges `entry` as `name` under `servers_key` into a JSON config file's text, keeping every other byte of the file.
pub fn merge_json_server(
    existing: Option<&str>,
    servers_key: &str,
    name: &str,
    entry: &Value,
) -> Result<String, ConfigEditRefusal> {
    let Some(text) = existing.filter(|text| !text.trim().is_empty()) else {
        return Ok(fresh_file(servers_key, name, entry));
    };
    json_server_entry(text, servers_key, name)?;
    let original: Value = serde_json::from_str(text).map_err(|_| malformed())?;
    let merged = place_entry(text, servers_key, name, entry)?;
    let edit_refused = || ConfigEditRefusal::new("could not be edited safely".to_owned());
    let after: Value = serde_json::from_str(&merged).map_err(|_| edit_refused())?;
    let placed = after
        .get(servers_key)
        .and_then(|servers| servers.get(name))
        .cloned();
    let rest_before = without_entry(original, servers_key, name);
    let rest_after = without_entry(after, servers_key, name);
    if placed.as_ref() != Some(entry) || rest_before != rest_after {
        return Err(edit_refused());
    }
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entry() -> Value {
        json!({"command": "ownserp", "args": ["serve"]})
    }

    fn merge(existing: Option<&str>) -> Result<String, ConfigEditRefusal> {
        merge_json_server(existing, "mcpServers", "ownserp", &entry())
    }

    #[test]
    fn a_missing_or_blank_file_gets_a_new_document() {
        for existing in [None, Some(""), Some("  \n")] {
            let merged = merge(existing).expect("new");
            let document: Value = serde_json::from_str(&merged).expect("json");
            assert_eq!(document, json!({"mcpServers": {"ownserp": entry()}}));
            assert!(merged.ends_with("}\n"));
        }
    }

    #[test]
    fn the_entry_is_added_beside_the_other_servers_and_keys() {
        let existing = concat!(
            "{\n",
            "  \"theme\": \"dark\",\n",
            "  \"mcpServers\": {\n",
            "    \"other\": {\"command\": \"other\"}\n",
            "  }\n",
            "}\n",
        );
        let merged = merge(Some(existing)).expect("merged");
        let head = concat!(
            "{\n",
            "  \"theme\": \"dark\",\n",
            "  \"mcpServers\": {\n",
            "    \"other\": {\"command\": \"other\"},\n",
            "    \"ownserp\": {\n",
            "      \"command\": \"ownserp\",\n",
        );
        assert!(merged.starts_with(head), "{merged}");
        let document: Value = serde_json::from_str(&merged).expect("json");
        assert_eq!(document["theme"], "dark");
        assert_eq!(document["mcpServers"]["other"]["command"], "other");
        assert_eq!(document["mcpServers"]["ownserp"], entry());
        assert_eq!(merge(Some(&merged)).expect("again"), merged);
    }

    #[test]
    fn a_file_without_the_servers_key_gains_it() {
        let merged = merge(Some("{\"theme\": \"dark\"}")).expect("merged");
        let document: Value = serde_json::from_str(&merged).expect("json");
        assert_eq!(document["theme"], "dark");
        assert_eq!(document["mcpServers"]["ownserp"], entry());
        let merged = merge(Some("{}\n")).expect("empty object");
        let document: Value = serde_json::from_str(&merged).expect("json");
        assert_eq!(document["mcpServers"]["ownserp"], entry());
    }

    #[test]
    fn an_old_entry_is_replaced_in_place() {
        let existing = "{\"mcpServers\": {\"ownserp\": {\"command\": \"/old\"}, \"b\": {}}}";
        let merged = merge(Some(existing)).expect("merged");
        let document: Value = serde_json::from_str(&merged).expect("json");
        assert_eq!(document["mcpServers"]["ownserp"], entry());
        assert_eq!(document["mcpServers"]["b"], json!({}));
    }

    #[test]
    fn a_shape_it_does_not_manage_is_refused() {
        for (existing, part) in [
            ("[1, 2]", "is not a JSON object"),
            ("{\"mcpServers\": []}", "not an object"),
            (
                "{\"mcpServers\": {\"ownserp\": \"x\"}}",
                "edit the file by hand",
            ),
            ("{\"mcpServers\": {", "is not valid JSON"),
        ] {
            let error = merge(Some(existing)).expect_err("refused");
            let message = error.to_string();
            assert!(message.contains(part), "{existing}: {message}");
            assert!(message.contains("nothing was written"), "{message}");
        }
    }

    #[test]
    fn the_existing_entry_is_read_when_it_is_an_object() {
        let existing = "{\"mcpServers\": {\"ownserp\": {\"disabled\": true}}}";
        assert_eq!(
            json_server_entry(existing, "mcpServers", "ownserp").expect("read"),
            Some(json!({"disabled": true}))
        );
        assert_eq!(
            json_server_entry("{}", "mcpServers", "ownserp").expect("read"),
            None
        );
    }
}
