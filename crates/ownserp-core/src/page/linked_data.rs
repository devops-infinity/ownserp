use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::{is_blocked_link, is_link_key};
use crate::text::{cap, sanitize};

type Node = Map<String, Value>;

const MAX_TEXT_CHARS: usize = 500;
const MAX_FACT_CHARS: usize = 512;
const MAX_DEPTH: usize = 4;
const MAX_ITEMS: usize = 50;
const MAX_NODES: usize = 32;
const MAX_BYTES: usize = 65_536;
const MAX_WALK_DEPTH: usize = 6;
const MAX_WALK_NODES: usize = 400;
const MAX_RESOLVES: usize = MAX_WALK_NODES;
const MAX_ENTITY_CHARS: usize = 10;
const DROPPED_KEYS: [&str; 8] = [
    "@context",
    "@graph",
    "@id",
    "articleBody",
    "isPartOf",
    "mainEntityOfPage",
    "potentialAction",
    "primaryImageOfPage",
];
const NAMED_TYPES: [&str; 3] = ["Person", "Organization", "Brand"];
const LIST_ITEM_KEYS: [&str; 5] = ["@type", "@id", "position", "name", "item"];
const UNRANKED_TYPES: [&str; 6] = [
    "Comment",
    "Review",
    "Answer",
    "Rating",
    "Person",
    "Organization",
];
const FALLBACK_TYPES: [&str; 3] = ["Product", "ItemList", "FAQPage"];

fn top_nodes<'a>(value: &'a Value, depth: usize, nodes: &mut Vec<&'a Node>) {
    if depth > MAX_WALK_DEPTH || nodes.len() >= MAX_WALK_NODES {
        return;
    }
    match value {
        Value::Array(items) => {
            for item in items {
                top_nodes(item, depth.saturating_add(1), nodes);
            }
        }
        Value::Object(map) => match map.get("@graph") {
            Some(graph) => top_nodes(graph, depth.saturating_add(1), nodes),
            None => nodes.push(map),
        },
        _ => {}
    }
}

fn type_name(node: &Node) -> Option<String> {
    let name = match node.get("@type")? {
        Value::String(kind) => sanitize(kind),
        Value::Array(kinds) => kinds
            .iter()
            .filter_map(Value::as_str)
            .map(sanitize)
            .filter(|kind| !kind.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        _ => return None,
    };
    (!name.is_empty()).then_some(name)
}

fn is_bare_reference(node: &Node) -> bool {
    node.contains_key("@id") && node.keys().all(|key| key == "@id" || key == "@type")
}

fn collect_references<'a>(value: &'a Value, depth: usize, found: &mut BTreeSet<&'a str>) {
    if depth > MAX_WALK_DEPTH {
        return;
    }
    match value {
        Value::Array(items) => {
            for item in items {
                collect_references(item, depth.saturating_add(1), found);
            }
        }
        Value::Object(map) if is_bare_reference(map) => {
            if let Some(id) = map.get("@id").and_then(Value::as_str) {
                found.insert(id);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_references(item, depth.saturating_add(1), found);
            }
        }
        _ => {}
    }
}

fn decoded(text: &str) -> String {
    if !text.contains(['&', '<']) {
        return text.to_owned();
    }
    decode_entities(&strip_tags(text))
}

fn strip_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        out.push_str(rest.get(..open).unwrap_or_default());
        let after = rest.get(open.saturating_add(1)..).unwrap_or_default();
        let starts_tag = after
            .chars()
            .next()
            .is_some_and(|next| next.is_ascii_alphabetic() || next == '/' || next == '!');
        if !starts_tag {
            out.push('<');
            rest = after;
            continue;
        }
        let Some(close) = after.find('>') else {
            out.push('<');
            out.push_str(after);
            return out;
        };
        out.push(' ');
        rest = after.get(close.saturating_add(1)..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)
        }
    }
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(rest.get(..amp).unwrap_or_default());
        let after = rest.get(amp.saturating_add(1)..).unwrap_or_default();
        let decoded = after
            .bytes()
            .take(MAX_ENTITY_CHARS.saturating_add(1))
            .position(|byte| byte == b';')
            .and_then(|end| Some((entity(after.get(..end)?)?, end)));
        match decoded {
            Some((character, end)) => {
                out.push(character);
                rest = after.get(end.saturating_add(1)..).unwrap_or_default();
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn clean_text(text: &str, max_chars: usize) -> Option<String> {
    let cleaned = cap(&sanitize(&decoded(text)), max_chars).0;
    (!cleaned.is_empty()).then_some(cleaned)
}

struct Graph<'a> {
    index: BTreeMap<&'a str, &'a Node>,
    open: Vec<&'a str>,
    resolved: BTreeMap<(&'a str, usize), (Option<Value>, usize)>,
    visits: usize,
    cuts: usize,
}

impl<'a> Graph<'a> {
    fn clean(&mut self, value: &'a Value, depth: usize) -> Option<Value> {
        match value {
            Value::Null => None,
            Value::Bool(_) | Value::Number(_) => Some(value.clone()),
            Value::String(text) => clean_text(text, MAX_TEXT_CHARS).map(Value::String),
            Value::Array(items) => self.clean_array(items, depth),
            Value::Object(map) => self.clean_object(map, depth),
        }
    }

    fn clean_array(&mut self, items: &'a [Value], depth: usize) -> Option<Value> {
        let mut kept: Vec<Value> = Vec::new();
        for item in items.iter().take(MAX_ITEMS) {
            if let Some(cleaned) = self.clean(item, depth)
                && !kept.contains(&cleaned)
            {
                kept.push(cleaned);
            }
        }
        if kept.len() > 1 {
            Some(Value::Array(kept))
        } else {
            kept.pop()
        }
    }

    fn clean_object(&mut self, node: &'a Node, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        if is_bare_reference(node) {
            return self.resolve(node, depth);
        }
        if let Some(name) = list_item_name(node) {
            return Some(Value::String(name));
        }
        let mut out = Map::new();
        if let Some(kind) = type_name(node) {
            out.insert("@type".to_owned(), Value::String(kind));
        }
        for (key, value) in node {
            if key == "@type" || DROPPED_KEYS.contains(&key.as_str()) {
                continue;
            }
            let name = sanitize(key);
            if name.is_empty() || out.contains_key(&name) {
                continue;
            }
            let cleaned = self.clean(value, depth.saturating_add(1));
            if let Some(cleaned) = cleaned.and_then(|cleaned| safe_links(&name, cleaned)) {
                out.insert(name, cleaned);
            }
        }
        if out.keys().all(|key| key == "@type") {
            return None;
        }
        Some(if depth > 0 {
            inlined(out)
        } else {
            Value::Object(out)
        })
    }

    fn resolve(&mut self, node: &'a Node, depth: usize) -> Option<Value> {
        let id = node.get("@id")?.as_str()?;
        if self.open.contains(&id) {
            self.cuts = self.cuts.saturating_add(1);
            return None;
        }
        if let Some((value, weight)) = self.resolved.get(&(id, depth)) {
            let spent = self.visits.saturating_add(*weight);
            if spent > MAX_RESOLVES {
                self.cuts = self.cuts.saturating_add(1);
                return None;
            }
            self.visits = spent;
            return value.clone();
        }
        let target = *self.index.get(id)?;
        if is_bare_reference(target) {
            return None;
        }
        if self.visits >= MAX_RESOLVES {
            self.cuts = self.cuts.saturating_add(1);
            return None;
        }
        let (visits, cuts) = (self.visits, self.cuts);
        self.visits = self.visits.saturating_add(1);
        self.open.push(id);
        let resolved = self.clean_object(target, depth);
        self.open.pop();
        // A result cut short by a cycle or the budget depends on the path, so it is not reused.
        if self.cuts == cuts {
            let weight = self.visits.saturating_sub(visits);
            self.resolved
                .insert((id, depth), (resolved.clone(), weight));
        }
        resolved
    }
}

fn list_item_name(node: &Node) -> Option<String> {
    if node.get("@type").and_then(Value::as_str) != Some("ListItem")
        || !node
            .keys()
            .all(|key| LIST_ITEM_KEYS.contains(&key.as_str()))
    {
        return None;
    }
    let item = node.get("item");
    node.get("name")
        .and_then(Value::as_str)
        .or_else(|| {
            item.and_then(|item| item.get("name"))
                .and_then(Value::as_str)
        })
        .or_else(|| item.and_then(Value::as_str))
        .and_then(|name| clean_text(name, MAX_TEXT_CHARS))
}

fn safe_links(key: &str, value: Value) -> Option<Value> {
    if !is_link_key(key) {
        return Some(value);
    }
    if is_blocked_link(&value, None) {
        return None;
    }
    match value {
        Value::Array(mut items) => {
            items.retain(|item| !is_blocked_link(item, None));
            if items.len() > 1 {
                Some(Value::Array(items))
            } else {
                items.pop()
            }
        }
        other => Some(other),
    }
}

fn inlined(node: Map<String, Value>) -> Value {
    let kind = node
        .get("@type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let short = if kind == "ImageObject" {
        node.get("url").or_else(|| node.get("contentUrl"))
    } else if NAMED_TYPES.contains(&kind) {
        node.get("name")
    } else {
        None
    };
    match short {
        Some(Value::String(text)) => Value::String(text.clone()),
        _ => Value::Object(node),
    }
}

pub(crate) fn simplify(jsonld: &Value) -> Vec<Value> {
    simplify_counted(jsonld).0
}

fn simplify_counted(jsonld: &Value) -> (Vec<Value>, usize) {
    let mut nodes = Vec::new();
    top_nodes(jsonld, 0, &mut nodes);
    let index: BTreeMap<&str, &Node> = nodes
        .iter()
        .filter_map(|node| Some((node.get("@id")?.as_str()?, *node)))
        .collect();
    let mut referenced = BTreeSet::new();
    for node in &nodes {
        for value in node.values() {
            collect_references(value, 0, &mut referenced);
        }
    }
    let mut graph = Graph {
        index,
        open: Vec::new(),
        resolved: BTreeMap::new(),
        visits: 0,
        cuts: 0,
    };
    let mut kept: Vec<Value> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut bytes = 0_usize;
    for node in nodes {
        let hidden = node
            .get("@type")
            .and_then(Value::as_str)
            .is_some_and(|kind| NAMED_TYPES.contains(&kind) || kind == "ImageObject")
            && node
                .get("@id")
                .and_then(Value::as_str)
                .is_some_and(|id| referenced.contains(id));
        if hidden {
            continue;
        }
        let own_id = node.get("@id").and_then(Value::as_str);
        graph.open.extend(own_id);
        let cleaned = graph.clean_object(node, 0);
        graph.open.clear();
        let Some(cleaned) = cleaned else {
            continue;
        };
        let text = cleaned.to_string();
        if kept.len() >= MAX_NODES || bytes.saturating_add(text.len()) > MAX_BYTES {
            break;
        }
        if seen.insert(text.clone()) {
            bytes = bytes.saturating_add(text.len());
            kept.push(cleaned);
        }
    }
    (kept, graph.visits)
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

fn write_property(out: &mut String, indent: usize, key: &str, value: &Value) {
    let pad = "  ".repeat(indent);
    match value {
        Value::Object(map) => {
            match map.get("@type").and_then(Value::as_str) {
                Some(kind) => out.push_str(&format!("{pad}- {key} ({kind}):\n")),
                None => out.push_str(&format!("{pad}- {key}:\n")),
            }
            for (name, item) in map.iter().filter(|(name, _)| *name != "@type") {
                write_property(out, indent.saturating_add(1), name, item);
            }
        }
        Value::Array(items) if items.iter().all(|item| scalar_text(item).is_some()) => {
            let joined: Vec<String> = items.iter().filter_map(scalar_text).collect();
            out.push_str(&format!("{pad}- {key}: {}\n", joined.join(", ")));
        }
        Value::Array(items) => {
            for item in items {
                write_property(out, indent, key, item);
            }
        }
        other => {
            if let Some(text) = scalar_text(other) {
                out.push_str(&format!("{pad}- {key}: {text}\n"));
            }
        }
    }
}

fn node_markdown(node: &Node) -> String {
    let kind = node.get("@type").and_then(Value::as_str).unwrap_or("Item");
    let mut out = format!("### {kind}\n");
    for (key, value) in node.iter().filter(|(key, _)| *key != "@type") {
        write_property(&mut out, 0, key, value);
    }
    out
}

fn is_fallback_type(node: &Node) -> bool {
    node.get("@type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.split(", ").any(|part| FALLBACK_TYPES.contains(&part)))
}

pub(crate) fn fallback_markdown(nodes: &[Value], shown: &str) -> Option<String> {
    let blocks: Vec<String> = nodes
        .iter()
        .filter_map(Value::as_object)
        .filter(|node| is_fallback_type(node))
        .filter(|node| {
            !node
                .get("description")
                .and_then(Value::as_str)
                .is_some_and(|description| shown.contains(description))
        })
        .map(node_markdown)
        .collect();
    (!blocks.is_empty()).then(|| blocks.join("\n"))
}

fn local_name(kind: &str) -> &str {
    kind.rsplit(['/', '#', ':']).next().unwrap_or(kind)
}

fn type_names(node: &Node) -> Vec<&str> {
    match node.get("@type") {
        Some(Value::String(kind)) => vec![local_name(kind)],
        Some(Value::Array(kinds)) => kinds
            .iter()
            .filter_map(Value::as_str)
            .map(local_name)
            .collect(),
        _ => Vec::new(),
    }
}

fn rank(node: &Node) -> Option<u8> {
    let kinds = type_names(node);
    if kinds.is_empty() {
        return Some(2);
    }
    kinds
        .into_iter()
        .filter(|kind| !UNRANKED_TYPES.contains(kind))
        .map(|kind| {
            if kind.ends_with("Article") || kind.ends_with("Posting") || kind == "Report" {
                0
            } else if kind.ends_with("Page") || kind == "CreativeWork" {
                1
            } else {
                2
            }
        })
        .min()
}

fn walk_nodes<'a>(value: &'a Value, depth: usize, nodes: &mut Vec<&'a Node>) {
    if depth > MAX_WALK_DEPTH || nodes.len() >= MAX_WALK_NODES {
        return;
    }
    match value {
        Value::Array(items) => {
            for item in items {
                walk_nodes(item, depth.saturating_add(1), nodes);
            }
        }
        Value::Object(map) => {
            nodes.push(map);
            if let Some(graph) = map.get("@graph") {
                walk_nodes(graph, depth.saturating_add(1), nodes);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Default)]
pub(crate) struct Ranked<'a> {
    ranked: Vec<(u8, &'a Node)>,
    all: Vec<&'a Node>,
}

impl<'a> Ranked<'a> {
    pub(crate) fn new(jsonld: Option<&'a Value>) -> Self {
        let mut all = Vec::new();
        if let Some(jsonld) = jsonld {
            walk_nodes(jsonld, 0, &mut all);
        }
        let mut ranked: Vec<(u8, &Node)> = all
            .iter()
            .filter_map(|node| Some((rank(node)?, *node)))
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        Self { ranked, all }
    }

    pub(crate) fn texts(&self, key: &str) -> Vec<String> {
        self.ranked
            .iter()
            .filter_map(|(_, node)| node.get(key).and_then(Value::as_str))
            .filter_map(|text| clean_text(text, MAX_FACT_CHARS))
            .collect()
    }

    pub(crate) fn primary_type(&self) -> Option<String> {
        let kinds = type_names(self.ranked.first()?.1);
        (!kinds.is_empty()).then(|| sanitize(&kinds.join(", ")))
    }

    pub(crate) fn link(&self, key: &str) -> Option<String> {
        self.ranked
            .iter()
            .find_map(|(_, node)| link_of(node.get(key)?))
    }

    pub(crate) fn words(&self, key: &str) -> Vec<String> {
        self.ranked
            .iter()
            .find_map(|(_, node)| match node.get(key)? {
                Value::String(text) => Some(text.split(',').map(str::to_owned).collect()),
                Value::Array(items) => Some(
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .unwrap_or_default()
            .iter()
            .filter_map(|word| clean_text(word, MAX_FACT_CHARS))
            .collect()
    }

    pub(crate) fn names(&self, key: &str) -> Vec<String> {
        let Some(best) = self
            .ranked
            .iter()
            .filter(|(_, node)| node.contains_key(key))
            .map(|(rank, _)| *rank)
            .next()
        else {
            return Vec::new();
        };
        let mut names: Vec<String> = Vec::new();
        for (_, node) in self.ranked.iter().filter(|(rank, _)| *rank == best) {
            for name in node
                .get(key)
                .map(|value| self.names_in(value))
                .unwrap_or_default()
            {
                if !name.starts_with("http") && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        names
    }

    fn names_in(&self, value: &Value) -> Vec<String> {
        match value {
            Value::String(name) => clean_text(name, MAX_FACT_CHARS).into_iter().collect(),
            Value::Array(items) => items
                .iter()
                .take(MAX_ITEMS)
                .flat_map(|item| self.names_in(item))
                .collect(),
            Value::Object(map) => {
                let named = map.get("name").or_else(|| {
                    let id = map.get("@id")?.as_str()?;
                    self.all
                        .iter()
                        .find(|node| node.get("@id").and_then(Value::as_str) == Some(id))?
                        .get("name")
                });
                named
                    .and_then(Value::as_str)
                    .and_then(|name| clean_text(name, MAX_FACT_CHARS))
                    .into_iter()
                    .collect()
            }
            _ => Vec::new(),
        }
    }
}

fn link_of(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => clean_text(text, MAX_FACT_CHARS),
        Value::Array(items) => items.iter().find_map(link_of),
        Value::Object(map) => map
            .get("url")
            .or_else(|| map.get("contentUrl"))
            .and_then(link_of),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_graph_flattens_and_its_references_resolve_to_names_and_links() {
        let jsonld = json!({
            "@context": "https://schema.org",
            "@graph": [
                {"@type": "WebSite", "@id": "#site"},
                {"@type": "Person", "@id": "#ann", "name": "Ann &amp; Bo"},
                {"@type": "ImageObject", "@id": "#img", "url": "https://example.com/a.png"},
                {
                    "@type": "NewsArticle",
                    "@id": "#article",
                    "headline": "<b>Rust</b> 2026 ships",
                    "author": {"@id": "#ann"},
                    "image": {"@id": "#img"},
                    "articleBody": "long body",
                    "isPartOf": {"@id": "#site"},
                    "breadcrumb": {"@type": "BreadcrumbList", "itemListElement": [
                        {"@type": "ListItem", "position": 1, "name": "Docs"},
                        {"@type": "ListItem", "position": 2, "item": {"name": "Guides"}}
                    ]},
                    "missing": {"@id": "#nowhere"},
                    "empty": null
                }
            ]
        });
        assert_eq!(
            simplify(&jsonld),
            vec![json!({
                "@type": "NewsArticle",
                "headline": "Rust 2026 ships",
                "author": "Ann & Bo",
                "image": "https://example.com/a.png",
                "breadcrumb": {"@type": "BreadcrumbList", "itemListElement": ["Docs", "Guides"]}
            })]
        );
    }

    #[test]
    fn cycles_depth_and_repeats_are_bounded() {
        let jsonld = json!([
            {"@type": "Thing", "@id": "#a", "name": "a", "next": {"@id": "#b"}},
            {"@type": "Thing", "@id": "#b", "name": "b", "next": {"@id": "#a"}},
            {"@type": "Thing", "name": "deep", "l1": {"l2": {"l3": {"l4": {"l5": {"l6": "gone"}}, "kept": 1}}}},
            {"@type": "Thing", "name": "deep", "l1": {"l2": {"l3": {"l4": {"l5": {"l6": "gone"}}, "kept": 1}}}},
            {"@type": ["Product", "Thing"], "name": "x".repeat(600), "tags": ["t", "t", "u"]}
        ]);
        let nodes = simplify(&jsonld);
        assert_eq!(nodes.len(), 4);
        assert_eq!(
            nodes[0],
            json!({"@type": "Thing", "name": "a", "next": {"@type": "Thing", "name": "b"}})
        );
        assert_eq!(nodes[2]["l1"], json!({"l2": {"l3": {"kept": 1}}}));
        assert_eq!(nodes[3]["@type"], json!("Product, Thing"));
        assert_eq!(
            nodes[3]["name"].as_str().map(|name| name.chars().count()),
            Some(500)
        );
        assert_eq!(nodes[3]["tags"], json!(["t", "u"]));
        assert!(simplify(&json!({"@type": "WebSite"})).is_empty());
        assert!(simplify(&json!("text")).is_empty());
    }

    #[test]
    fn html_and_entities_leave_the_text() {
        assert_eq!(
            decoded("a <br/>b &lt;c&gt; &#233;&#x41; 1 < 2 &unknown; &"),
            "a  b <c> éA 1 < 2 &unknown; &"
        );
        assert_eq!(clean_text("  <p></p>  ", 10), None);
    }

    #[test]
    fn long_runs_of_unclosed_tags_and_entities_come_back_unchanged() {
        let tags = "<a".repeat(500_000);
        assert_eq!(decoded(&tags), tags);
        let entities = "&a".repeat(500_000);
        assert_eq!(decoded(&entities), entities);
        let mut comparisons = "< ".repeat(500_000);
        comparisons.push('>');
        assert_eq!(decoded(&comparisons), comparisons);
    }

    #[test]
    fn a_fanned_out_reference_chain_stays_within_the_visit_budget() {
        let chain: Vec<Value> = (0..5_usize)
            .map(|index| {
                let mut node = Map::new();
                node.insert("@type".to_owned(), json!("Thing"));
                node.insert("@id".to_owned(), json!(format!("#n{index}")));
                node.insert("name".to_owned(), json!(format!("node {index}")));
                if index < 4 {
                    let next = json!({"@id": format!("#n{}", index + 1)});
                    for key in 0..20 {
                        node.insert(format!("k{key}"), Value::Array(vec![next.clone(); 50]));
                    }
                }
                Value::Object(node)
            })
            .collect();
        let jsonld = Value::Array(chain);
        let (nodes, visits) = simplify_counted(&jsonld);
        assert!((1..=MAX_RESOLVES).contains(&visits), "visits: {visits}");
        assert!(!nodes.is_empty());
        assert_eq!(simplify(&jsonld), nodes);
    }

    #[test]
    fn a_node_referenced_twice_resolves_the_same_both_times() {
        let jsonld = json!([
            {"@type": "Thing", "@id": "#shared", "name": "shared"},
            {"@type": "Thing", "name": "user", "first": {"@id": "#shared"}, "second": {"@id": "#shared"}}
        ]);
        let (nodes, visits) = simplify_counted(&jsonld);
        assert_eq!(
            nodes[1],
            json!({"@type": "Thing", "name": "user", "first": {"@type": "Thing", "name": "shared"}, "second": {"@type": "Thing", "name": "shared"}})
        );
        assert_eq!(visits, 2);
    }

    #[test]
    fn product_list_and_faq_data_become_markdown_unless_already_shown() {
        let nodes = simplify(&json!([
            {"@type": "Product", "name": "Lamp", "offers": {"@type": "Offer", "price": 499, "priceCurrency": "BDT"}, "color": ["red", "blue"]},
            {"@type": "FAQPage", "description": "already on the page"},
            {"@type": "Article", "headline": "not used"}
        ]));
        assert_eq!(
            fallback_markdown(&nodes, "text that is already on the page here").as_deref(),
            Some(
                "### Product\n- name: Lamp\n- offers (Offer):\n  - price: 499\n  - priceCurrency: BDT\n- color: red, blue\n"
            )
        );
        assert_eq!(fallback_markdown(&nodes[2..], ""), None);
    }

    #[test]
    fn page_facts_come_from_the_best_ranked_entity() {
        let jsonld = json!({"@graph": [
            {"@type": "Organization", "name": "Org", "datePublished": "1999-01-01"},
            {"@type": "Comment", "author": "Commenter", "datePublished": "2020-01-01"},
            {"@type": "WebPage", "datePublished": "2024-02-02", "author": "Page Writer"},
            {"@type": "https://schema.org/BlogPosting", "datePublished": "2025-03-03",
             "author": [{"@id": "#ben"}, "https://example.com/me", {"name": "Cy"}],
             "image": [{"@type": "ImageObject", "contentUrl": "https://example.com/i.png"}],
             "keywords": "rust, async"},
            {"@type": "Person", "@id": "#ben", "name": "Ben Johnson"}
        ]});
        let ranked = Ranked::new(Some(&jsonld));
        assert_eq!(ranked.texts("datePublished"), ["2025-03-03", "2024-02-02"]);
        assert_eq!(ranked.names("author"), ["Ben Johnson", "Cy"]);
        assert_eq!(
            ranked.link("image").as_deref(),
            Some("https://example.com/i.png")
        );
        assert_eq!(ranked.words("keywords"), ["rust", "async"]);
        assert_eq!(ranked.primary_type().as_deref(), Some("BlogPosting"));
        assert!(Ranked::new(None).texts("datePublished").is_empty());
    }

    #[test]
    fn image_and_video_links_with_unsafe_schemes_leave_the_data() {
        let jsonld = json!({
            "@type": "VideoObject",
            "name": "Clip",
            "description": "Note: a colon in text stays",
            "thumbnailUrl": ["javascript:alert(1)", "https://example.com/t.png"],
            "contentUrl": "javascript:alert(2)",
            "embedUrl": " JavaScript:alert(3)",
            "image": {
                "@type": "ImageObject",
                "url": "javascript:alert(4)",
                "contentUrl": "https://example.com/i.png"
            },
            "logo": ["javascript:alert(5)"]
        });
        assert_eq!(
            simplify(&jsonld),
            vec![json!({
                "@type": "VideoObject",
                "name": "Clip",
                "description": "Note: a colon in text stays",
                "thumbnailUrl": "https://example.com/t.png",
                "image": "https://example.com/i.png"
            })]
        );
    }
}
