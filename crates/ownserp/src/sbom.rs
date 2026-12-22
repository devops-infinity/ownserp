use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use clap::Args;
use ownserp_core::serde_json::{self, Map, Value, json};

use crate::atomic_file::{WORLD_READABLE, write_atomically};
use crate::exit::CommandExit;
use crate::help_text::FILES;
use crate::output::{page, show, show_raw};
use crate::ui::Row;

const SPEC_VERSION: &str = "1.6";
const LATEST_EPOCH: u64 = 253_402_300_799;
const COMPONENT_GAPS: [(&str, &str); 3] = [
    ("authors", "ownserp:sbom:producer"),
    ("licenses", "ownserp:sbom:license"),
    ("hashes", "ownserp:sbom:hash"),
];

#[derive(Debug, Args)]
pub(crate) struct SbomArgs {
    #[arg(
        long,
        value_name = "PATH",
        help_heading = FILES,
        help = "Cargo.lock to read",
        long_help = "Cargo.lock to read. Without it, the first one in the current folder or a folder above it counts."
    )]
    pub(crate) lockfile: Option<PathBuf>,
    #[arg(
        long,
        value_name = "PATH",
        help_heading = FILES,
        help = "Write to this file instead of stdout"
    )]
    pub(crate) output: Option<PathBuf>,
    #[arg(
        long,
        requires = "output",
        help_heading = FILES,
        help = "Replace the --output file"
    )]
    pub(crate) force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Member {
    name: String,
    version: String,
    authors: Vec<String>,
    license: Option<String>,
    description: Option<String>,
    dependencies: BTreeSet<String>,
}

pub(crate) fn run(args: SbomArgs) -> anyhow::Result<()> {
    let lockfile = match args.lockfile {
        Some(path) if path.is_file() => path,
        Some(path) => {
            return Err(CommandExit::usage(format!(
                "{} is not a file; pass --lockfile with the path to the workspace Cargo.lock",
                path.display()
            )));
        }
        None => {
            let start = std::env::current_dir().context("reading the current folder")?;
            lockfile_above(&start).ok_or_else(|| missing_lockfile(&start))?
        }
    };
    if let Some(path) = &args.output
        && !args.force
        && std::fs::symlink_metadata(path).is_ok()
    {
        return Err(CommandExit::usage(format!(
            "{} already exists; pass --force to replace it",
            path.display()
        )));
    }
    let workspace = lockfile.parent().unwrap_or_else(|| Path::new("."));
    let members = workspace_members(workspace)?;
    check_root(&members, env!("CARGO_PKG_VERSION"), &lockfile)?;
    let lock_text = std::fs::read_to_string(&lockfile)
        .with_context(|| format!("reading {}", lockfile.display()))?;
    let timestamp = timestamp(std::env::var("SOURCE_DATE_EPOCH").ok().as_deref())?;
    let document = build_document(&lock_text, &members, &timestamp)
        .with_context(|| format!("building the bill of materials from {}", lockfile.display()))?;
    let bytes = render(&document)?;
    match args.output {
        Some(path) => {
            write_atomically(&path, &bytes, WORLD_READABLE)?;
            let mut page = page();
            page.change(
                "Wrote the bill of materials.",
                vec![Row::path("File", &path)],
            );
            show(page)
        }
        None => show_raw(&bytes),
    }
}

fn check_root(members: &[Member], version: &str, lockfile: &Path) -> anyhow::Result<()> {
    let name = env!("CARGO_PKG_NAME");
    let Some(root) = members.iter().find(|member| member.name == name) else {
        return Err(CommandExit::usage(format!(
            "the workspace of {} has no {name} package, so it is not an ownserp checkout; pass --lockfile with the Cargo.lock of the ownserp {version} source",
            lockfile.display()
        )));
    };
    if root.version != version {
        return Err(CommandExit::usage(format!(
            "the workspace of {} is {name} {}, but this binary is {name} {version}; pass --lockfile with the Cargo.lock of the {version} source",
            lockfile.display(),
            root.version
        )));
    }
    Ok(())
}

fn lockfile_above(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .map(|folder| folder.join("Cargo.lock"))
        .find(|candidate| candidate.is_file())
}

fn missing_lockfile(start: &Path) -> anyhow::Error {
    CommandExit::usage(format!(
        "no Cargo.lock in {} or any folder above it; this command reads the source tree, so run it inside an ownserp checkout or pass --lockfile with the path to its Cargo.lock",
        start.display()
    ))
}

fn read_table(path: &Path) -> anyhow::Result<toml::Table> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

fn workspace_members(root: &Path) -> anyhow::Result<Vec<Member>> {
    let manifest_path = root.join("Cargo.toml");
    let manifest = read_table(&manifest_path)?;
    let workspace = manifest.get("workspace").and_then(toml::Value::as_table);
    let inherited = workspace
        .and_then(|table| table.get("package"))
        .and_then(toml::Value::as_table);
    let shared = workspace
        .and_then(|table| table.get("dependencies"))
        .and_then(toml::Value::as_table);
    let mut members = Vec::new();
    if manifest.contains_key("package") {
        members.push(member_of(&manifest, inherited, shared, &manifest_path)?);
    }
    for folder in member_folders(root, workspace)? {
        let path = folder.join("Cargo.toml");
        members.push(member_of(&read_table(&path)?, inherited, shared, &path)?);
    }
    members.sort();
    members.dedup_by(|left, right| left.name == right.name);
    if members.is_empty() {
        return Err(CommandExit::usage(format!(
            "{} names no package; pass --lockfile with the Cargo.lock of an ownserp checkout",
            manifest_path.display()
        )));
    }
    Ok(members)
}

fn string_list(table: Option<&toml::Table>, key: &str) -> Vec<String> {
    table
        .and_then(|table| table.get(key))
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn member_folders(root: &Path, workspace: Option<&toml::Table>) -> anyhow::Result<Vec<PathBuf>> {
    let excluded: BTreeSet<PathBuf> = string_list(workspace, "exclude")
        .iter()
        .map(|entry| root.join(entry))
        .collect();
    let mut folders = Vec::new();
    for pattern in string_list(workspace, "members") {
        folders.extend(expand_pattern(root, &pattern)?);
    }
    folders.retain(|folder| !excluded.contains(folder));
    folders.sort();
    folders.dedup();
    Ok(folders)
}

fn expand_pattern(root: &Path, pattern: &str) -> anyhow::Result<Vec<PathBuf>> {
    if pattern == "." {
        return Ok(Vec::new());
    }
    let Some(parent) = pattern.strip_suffix("/*") else {
        if pattern.contains(['*', '?', '[']) {
            return Err(CommandExit::usage(format!(
                "the workspace member pattern {pattern} is not supported; list the member folders or end the pattern with /*"
            )));
        }
        return Ok(vec![root.join(pattern)]);
    };
    let parent = root.join(parent);
    let mut folders = Vec::new();
    for entry in
        std::fs::read_dir(&parent).with_context(|| format!("listing {}", parent.display()))?
    {
        let folder = entry
            .with_context(|| format!("listing {}", parent.display()))?
            .path();
        if folder.join("Cargo.toml").is_file() {
            folders.push(folder);
        }
    }
    Ok(folders)
}

fn member_of(
    manifest: &toml::Table,
    inherited: Option<&toml::Table>,
    shared: Option<&toml::Table>,
    path: &Path,
) -> anyhow::Result<Member> {
    let refused = |problem: &str| CommandExit::usage(format!("{} has {problem}", path.display()));
    let package = manifest
        .get("package")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| refused("no [package] table"))?;
    let field = |key: &str| match package.get(key) {
        Some(toml::Value::String(text)) => Some(text.clone()),
        Some(toml::Value::Table(table))
            if table.get("workspace").and_then(toml::Value::as_bool) == Some(true) =>
        {
            inherited
                .and_then(|table| table.get(key))
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        }
        _ => None,
    };
    let name = field("name").ok_or_else(|| refused("no package name"))?;
    let author_table = match package.get("authors") {
        Some(toml::Value::Table(table))
            if table.get("workspace").and_then(toml::Value::as_bool) == Some(true) =>
        {
            inherited
        }
        _ => Some(package),
    };
    Ok(Member {
        name,
        version: field("version").unwrap_or_else(|| "0.0.0".to_owned()),
        authors: string_list(author_table, "authors"),
        license: field("license"),
        description: field("description"),
        dependencies: runtime_dependencies(manifest, shared),
    })
}

fn runtime_dependencies(manifest: &toml::Table, shared: Option<&toml::Table>) -> BTreeSet<String> {
    const KINDS: [&str; 2] = ["dependencies", "build-dependencies"];
    let mut tables: Vec<&toml::Table> = KINDS
        .iter()
        .filter_map(|kind| manifest.get(*kind).and_then(toml::Value::as_table))
        .collect();
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        for target in targets.values().filter_map(toml::Value::as_table) {
            tables.extend(
                KINDS
                    .iter()
                    .filter_map(|kind| target.get(*kind).and_then(toml::Value::as_table)),
            );
        }
    }
    tables
        .iter()
        .flat_map(|table| table.iter())
        .map(|(key, spec)| package_name(key, spec, shared))
        .collect()
}

fn package_name(key: &str, spec: &toml::Value, shared: Option<&toml::Table>) -> String {
    let renamed = |spec: &toml::Value| {
        spec.get("package")
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
    };
    let inherits = spec.get("workspace").and_then(toml::Value::as_bool) == Some(true);
    renamed(spec)
        .or_else(|| {
            shared
                .filter(|_| inherits)
                .and_then(|table| table.get(key))
                .and_then(renamed)
        })
        .unwrap_or_else(|| key.to_owned())
}

fn timestamp(source_date_epoch: Option<&str>) -> anyhow::Result<String> {
    let seconds = match source_date_epoch
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
    {
        Some(raw) => raw
            .parse::<u64>()
            .ok()
            .filter(|seconds| *seconds <= LATEST_EPOCH)
            .ok_or_else(|| {
                CommandExit::usage(format!(
                    "SOURCE_DATE_EPOCH is {raw:?}; set it to whole seconds since 1970, or unset it"
                ))
            })?,
        None => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs()),
    };
    Ok(ownserp_core::rfc3339(seconds))
}

fn purl(name: &str, version: &str) -> String {
    let encode = |text: &str| {
        text.chars()
            .map(|character| match character {
                'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '.' | '_' | '~' => character.to_string(),
                other => {
                    let mut buffer = [0_u8; 4];
                    other
                        .encode_utf8(&mut buffer)
                        .bytes()
                        .map(|byte| format!("%{byte:02X}"))
                        .collect()
                }
            })
            .collect::<String>()
    };
    format!("pkg:cargo/{}@{}", encode(name), encode(version))
}

fn text_of<'a>(package: &'a toml::Value, key: &str) -> Option<&'a str> {
    package.get(key).and_then(toml::Value::as_str)
}

type Graph = BTreeMap<String, BTreeSet<String>>;

fn build_document(lock_text: &str, members: &[Member], timestamp: &str) -> anyhow::Result<Value> {
    let lock: toml::Table = toml::from_str(lock_text).context("parsing the lock file")?;
    let packages: &[toml::Value] = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let root = members
        .iter()
        .find(|member| member.name == env!("CARGO_PKG_NAME"))
        .ok_or_else(|| {
            CommandExit::usage(format!(
                "the workspace has no {} package",
                env!("CARGO_PKG_NAME")
            ))
        })?;
    let root_reference = purl(&root.name, &root.version);
    let versions = index_versions(packages);
    let (mut components, mut graph) =
        collect_components(packages, members, &versions, &root_reference);
    if !graph.contains_key(&root_reference) {
        return Err(CommandExit::usage(format!(
            "the lock file does not list {} {}; it does not belong to this workspace, or it needs cargo generate-lockfile",
            root.name, root.version
        )));
    }
    prune_unreachable(&root_reference, &mut graph, &mut components);
    let mut document = json!({
        "bomFormat": "CycloneDX",
        "specVersion": SPEC_VERSION,
        "serialNumber": "",
        "version": 1,
        "metadata": {
            "timestamp": timestamp,
            "lifecycles": [{ "phase": "pre-build" }],
            "tools": {
                "components": [{
                    "type": "application",
                    "name": env!("CARGO_PKG_NAME"),
                    "version": env!("CARGO_PKG_VERSION"),
                }],
            },
            "component": root_component(root, &root_reference),
            // The author is whoever runs this command, and no input names that entity.
            "properties": [unknown_property("ownserp:sbom:author")],
        },
        "components": components.into_values().collect::<Vec<Value>>(),
        "dependencies": dependency_entries(&graph),
    });
    let content = serde_json::to_vec(&document).context("encoding the bill of materials")?;
    if let Some(fields) = document.as_object_mut() {
        fields.insert("serialNumber".to_owned(), json!(serial_number(&content)));
    }
    Ok(document)
}

// Derived from the content, so a repeat run with the same SOURCE_DATE_EPOCH keeps the serial.
fn serial_number(content: &[u8]) -> String {
    const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let hash = content.iter().fold(OFFSET, |hash, byte| {
        (hash ^ u128::from(*byte)).wrapping_mul(PRIME)
    });
    let kept = hash & !(0xf_u128 << 76) & !(0b11_u128 << 62);
    let uuid = kept | (0x8_u128 << 76) | (0b10_u128 << 62);
    format!(
        "urn:uuid:{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        uuid >> 96,
        (uuid >> 80) & 0xffff,
        (uuid >> 64) & 0xffff,
        (uuid >> 48) & 0xffff,
        uuid & 0xffff_ffff_ffff
    )
}

fn unknown_property(name: &str) -> Value {
    json!({ "name": name, "value": "unknown" })
}

fn declare_unknowns(fields: &mut Map<String, Value>) {
    let missing: Vec<Value> = COMPONENT_GAPS
        .iter()
        .filter(|(key, _)| !fields.contains_key(*key))
        .map(|(_, name)| unknown_property(name))
        .collect();
    if !missing.is_empty() {
        fields.insert("properties".to_owned(), Value::Array(missing));
    }
}

fn contact(author: &str) -> Option<Value> {
    let author = author.trim();
    let (name, email) = author
        .strip_suffix('>')
        .and_then(|text| text.rsplit_once('<'))
        .map_or((author, ""), |(name, email)| (name.trim(), email.trim()));
    if name.is_empty() {
        return None;
    }
    Some(if email.is_empty() {
        json!({ "name": name })
    } else {
        json!({ "name": name, "email": email })
    })
}

fn commit_identifier(source: &str) -> Option<String> {
    let (_, commit) = source.strip_prefix("git+")?.rsplit_once('#')?;
    (commit.len() == 40
        && commit
            .chars()
            .all(|character| character.is_ascii_hexdigit()))
    .then(|| format!("swh:1:rev:{}", commit.to_ascii_lowercase()))
}

fn index_versions(packages: &[toml::Value]) -> BTreeMap<&str, BTreeSet<&str>> {
    let mut versions: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for package in packages {
        if let (Some(name), Some(version)) = (text_of(package, "name"), text_of(package, "version"))
        {
            versions.entry(name).or_default().insert(version);
        }
    }
    versions
}

fn collect_components(
    packages: &[toml::Value],
    members: &[Member],
    versions: &BTreeMap<&str, BTreeSet<&str>>,
    root_reference: &str,
) -> (BTreeMap<String, Value>, Graph) {
    let members_by_name: BTreeMap<&str, &Member> = members
        .iter()
        .map(|member| (member.name.as_str(), member))
        .collect();
    let mut components: BTreeMap<String, Value> = BTreeMap::new();
    let mut graph = Graph::new();
    for package in packages {
        let (Some(name), Some(version)) = (text_of(package, "name"), text_of(package, "version"))
        else {
            continue;
        };
        let reference = purl(name, version);
        if graph.contains_key(&reference) {
            continue;
        }
        let member = members_by_name
            .get(name)
            .copied()
            .filter(|member| member.version == version && package.get("source").is_none());
        graph.insert(
            reference.clone(),
            dependency_references(package, versions, member.map(|member| &member.dependencies)),
        );
        if reference == root_reference {
            continue;
        }
        components.insert(
            reference.clone(),
            component(package, name, version, &reference, member),
        );
    }
    (components, graph)
}

fn prune_unreachable(
    root_reference: &str,
    graph: &mut Graph,
    components: &mut BTreeMap<String, Value>,
) {
    let reachable = reachable_from(root_reference, graph);
    graph.retain(|reference, _| reachable.contains(reference));
    components.retain(|reference, _| reachable.contains(reference));
}

fn dependency_entries(graph: &Graph) -> Vec<Value> {
    graph
        .iter()
        .map(|(reference, targets)| {
            let targets: Vec<&String> = targets
                .iter()
                .filter(|target| graph.contains_key(*target))
                .collect();
            json!({ "ref": reference, "dependsOn": targets })
        })
        .collect()
}

fn root_component(root: &Member, root_reference: &str) -> Value {
    let mut fields = Map::new();
    fields.insert("type".to_owned(), json!("application"));
    fields.insert("bom-ref".to_owned(), json!(root_reference));
    fields.insert("name".to_owned(), json!(root.name));
    fields.insert("version".to_owned(), json!(root.version));
    fields.insert("purl".to_owned(), json!(root_reference));
    add_member_fields(&mut fields, root);
    declare_unknowns(&mut fields);
    Value::Object(fields)
}

fn reachable_from(root: &str, graph: &Graph) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut pending = vec![root.to_owned()];
    while let Some(reference) = pending.pop() {
        if seen.contains(&reference) {
            continue;
        }
        if let Some(targets) = graph.get(&reference) {
            pending.extend(
                targets
                    .iter()
                    .filter(|target| !seen.contains(*target))
                    .cloned(),
            );
        }
        seen.insert(reference);
    }
    seen
}

fn dependency_references(
    package: &toml::Value,
    versions: &BTreeMap<&str, BTreeSet<&str>>,
    allowed: Option<&BTreeSet<String>>,
) -> BTreeSet<String> {
    package
        .get("dependencies")
        .and_then(toml::Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(toml::Value::as_str)
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let name = words.next()?;
            if allowed.is_some_and(|names| !names.contains(name)) {
                return None;
            }
            match words.next() {
                Some(version) => Some(purl(name, version)),
                None => {
                    let known = versions.get(name)?;
                    let mut only = known.iter();
                    match (only.next(), only.next()) {
                        (Some(version), None) => Some(purl(name, version)),
                        _ => None,
                    }
                }
            }
        })
        .collect()
}

fn add_member_fields(fields: &mut Map<String, Value>, member: &Member) {
    if let Some(description) = &member.description {
        fields.insert("description".to_owned(), json!(description));
    }
    let authors: Vec<Value> = member
        .authors
        .iter()
        .filter_map(|author| contact(author))
        .collect();
    if !authors.is_empty() {
        fields.insert("authors".to_owned(), Value::Array(authors));
    }
    if let Some(license) = &member.license {
        fields.insert("licenses".to_owned(), json!([{ "expression": license }]));
    }
}

fn component(
    package: &toml::Value,
    name: &str,
    version: &str,
    reference: &str,
    member: Option<&Member>,
) -> Value {
    let mut fields = Map::new();
    fields.insert("type".to_owned(), json!("library"));
    fields.insert("bom-ref".to_owned(), json!(reference));
    fields.insert("name".to_owned(), json!(name));
    fields.insert("version".to_owned(), json!(version));
    fields.insert("purl".to_owned(), json!(reference));
    if let Some(member) = member {
        add_member_fields(&mut fields, member);
    }
    if let Some(checksum) = text_of(package, "checksum").filter(|digest| {
        digest.len() == 64
            && digest
                .chars()
                .all(|character| character.is_ascii_hexdigit())
    }) {
        fields.insert(
            "hashes".to_owned(),
            json!([{ "alg": "SHA-256", "content": checksum.to_ascii_lowercase() }]),
        );
    }
    if let Some((kind, url)) =
        text_of(package, "source").and_then(|source| source_reference(source, name, version))
    {
        fields.insert(
            "externalReferences".to_owned(),
            json!([{ "type": kind, "url": url }]),
        );
    }
    if let Some(identifier) = text_of(package, "source").and_then(commit_identifier) {
        fields.insert("swhid".to_owned(), json!([identifier]));
    }
    declare_unknowns(&mut fields);
    Value::Object(fields)
}

fn source_reference(source: &str, name: &str, version: &str) -> Option<(&'static str, String)> {
    if let Some(repository) = source.strip_prefix("git+") {
        let url = repository.split(['?', '#']).next().unwrap_or(repository);
        return Some(("vcs", url.to_owned()));
    }
    let registry = source
        .strip_prefix("registry+")
        .or_else(|| source.strip_prefix("sparse+"))?;
    if matches!(
        registry.trim_end_matches('/'),
        "https://github.com/rust-lang/crates.io-index" | "https://index.crates.io"
    ) {
        return Some((
            "distribution",
            format!("https://static.crates.io/crates/{name}/{name}-{version}.crate"),
        ));
    }
    Some(("distribution", registry.to_owned()))
}

fn render(document: &Value) -> anyhow::Result<Vec<u8>> {
    let mut bytes =
        serde_json::to_vec_pretty(document).context("encoding the bill of materials")?;
    bytes.push(b'\n');
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::scratch::scratch_folder;

    const LOCK: &str = r#"
version = 4

[[package]]
name = "ownserp"
version = "2.0.0"
dependencies = ["ownserp-core", "serde 1.0.200", "lib-git"]

[[package]]
name = "ownserp-core"
version = "2.0.0"
dependencies = ["serde 1.0.200", "serde 0.9.0 (registry+https://github.com/rust-lang/crates.io-index)"]

[[package]]
name = "serde"
version = "1.0.200"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789"

[[package]]
name = "serde"
version = "0.9.0"
source = "sparse+https://index.crates.io/"
checksum = "not-a-digest"

[[package]]
name = "lib-git"
version = "0.3.0"
source = "git+https://github.com/acme/lib-git?branch=main#abc123"
"#;

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    fn member(name: &str, version: &str) -> Member {
        Member {
            name: name.to_owned(),
            version: version.to_owned(),
            authors: Vec::new(),
            license: None,
            description: None,
            dependencies: BTreeSet::new(),
        }
    }

    fn members() -> Vec<Member> {
        vec![
            Member {
                license: Some("MIT OR Apache-2.0".to_owned()),
                description: Some("the binary".to_owned()),
                dependencies: names(&["ownserp-core", "serde", "lib-git"]),
                ..member("ownserp", "2.0.0")
            },
            Member {
                license: Some("MIT OR Apache-2.0".to_owned()),
                dependencies: names(&["serde"]),
                ..member("ownserp-core", "2.0.0")
            },
        ]
    }

    fn document() -> Value {
        build_document(LOCK, &members(), "2023-11-14T22:13:20Z").expect("document")
    }

    fn component_named<'a>(document: &'a Value, reference: &str) -> &'a Value {
        document["components"]
            .as_array()
            .expect("components")
            .iter()
            .find(|component| component["bom-ref"] == json!(reference))
            .expect("component")
    }

    #[test]
    fn the_lockfile_is_found_in_a_folder_above() {
        let root = scratch_folder("sbom", "above");
        let nested = root.join("crates/ownserp/src");
        std::fs::create_dir_all(&nested).expect("nested");
        std::fs::write(root.join("Cargo.lock"), "").expect("lock");
        assert_eq!(lockfile_above(&nested), Some(root.join("Cargo.lock")));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn a_missing_lockfile_exits_two_and_names_the_flag() {
        let error = missing_lockfile(Path::new("/opt/ownserp/bin"));
        let exit = error.downcast_ref::<CommandExit>().expect("exit");
        assert_eq!(exit.code, 2);
        let message = exit.message.as_deref().unwrap_or_default();
        assert!(message.contains("--lockfile"), "{message}");
        assert!(message.contains("/opt/ownserp/bin"), "{message}");
    }

    #[test]
    fn the_document_names_the_root_and_its_metadata() {
        let document = document();
        assert_eq!(document["bomFormat"], json!("CycloneDX"));
        assert_eq!(document["specVersion"], json!("1.6"));
        let metadata = &document["metadata"];
        assert_eq!(metadata["timestamp"], json!("2023-11-14T22:13:20Z"));
        assert_eq!(
            metadata["tools"]["components"][0]["name"],
            json!(env!("CARGO_PKG_NAME"))
        );
        let root = &metadata["component"];
        assert_eq!(root["type"], json!("application"));
        assert_eq!(root["purl"], json!("pkg:cargo/ownserp@2.0.0"));
        assert_eq!(
            root["licenses"][0]["expression"],
            json!("MIT OR Apache-2.0")
        );
        assert_eq!(root["description"], json!("the binary"));
        assert!(
            document["components"]
                .as_array()
                .expect("components")
                .iter()
                .all(|component| component["bom-ref"] != json!("pkg:cargo/ownserp@2.0.0"))
        );
    }

    #[test]
    fn components_carry_hashes_sources_and_member_licenses() {
        let document = document();
        let serde = component_named(&document, "pkg:cargo/serde@1.0.200");
        assert_eq!(serde["hashes"][0]["alg"], json!("SHA-256"));
        assert_eq!(
            serde["hashes"][0]["content"],
            json!("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
        );
        assert_eq!(
            serde["externalReferences"][0]["url"],
            json!("https://static.crates.io/crates/serde/serde-1.0.200.crate")
        );
        let old = component_named(&document, "pkg:cargo/serde@0.9.0");
        assert!(old.get("hashes").is_none());
        assert_eq!(old["externalReferences"][0]["type"], json!("distribution"));
        let git = component_named(&document, "pkg:cargo/lib-git@0.3.0");
        assert_eq!(git["externalReferences"][0]["type"], json!("vcs"));
        assert_eq!(
            git["externalReferences"][0]["url"],
            json!("https://github.com/acme/lib-git")
        );
        let core = component_named(&document, "pkg:cargo/ownserp-core@2.0.0");
        assert_eq!(
            core["licenses"][0]["expression"],
            json!("MIT OR Apache-2.0")
        );
        assert!(core.get("externalReferences").is_none());
    }

    const ELEMENTS_LOCK: &str = r#"
version = 4

[[package]]
name = "ownserp"
version = "2.0.0"
dependencies = ["lib-git", "serde"]

[[package]]
name = "lib-git"
version = "0.3.0"
source = "git+https://github.com/acme/lib-git?branch=main#0123456789ABCDEF0123456789abcdef01234567"

[[package]]
name = "serde"
version = "1.0.200"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
"#;

    fn elements_document(timestamp: &str) -> Value {
        let root = Member {
            authors: vec![
                "Ada Lovelace <ada@example.com>".to_owned(),
                "Grace Hopper".to_owned(),
            ],
            license: Some("MIT".to_owned()),
            dependencies: names(&["lib-git", "serde"]),
            ..member("ownserp", "2.0.0")
        };
        build_document(ELEMENTS_LOCK, &[root], timestamp).expect("document")
    }

    #[test]
    fn the_document_carries_each_minimum_element_or_says_it_is_unknown() {
        let mut document = elements_document("2023-11-14T22:13:20Z");
        let serial = document["serialNumber"].clone();
        document
            .as_object_mut()
            .expect("object")
            .insert("serialNumber".to_owned(), json!(""));
        let content = serde_json::to_vec(&document).expect("content");
        assert_eq!(serial, json!(serial_number(&content)));
        let metadata = json!({
            "timestamp": "2023-11-14T22:13:20Z",
            "lifecycles": [{ "phase": "pre-build" }],
            "tools": {
                "components": [{
                    "type": "application",
                    "name": "ownserp",
                    "version": env!("CARGO_PKG_VERSION"),
                }],
            },
            "component": {
                "type": "application",
                "bom-ref": "pkg:cargo/ownserp@2.0.0",
                "name": "ownserp",
                "version": "2.0.0",
                "purl": "pkg:cargo/ownserp@2.0.0",
                "authors": [
                    { "name": "Ada Lovelace", "email": "ada@example.com" },
                    { "name": "Grace Hopper" }
                ],
                "licenses": [{ "expression": "MIT" }],
                "properties": [{ "name": "ownserp:sbom:hash", "value": "unknown" }],
            },
            "properties": [{ "name": "ownserp:sbom:author", "value": "unknown" }],
        });
        let components = json!([
            {
                "type": "library",
                "bom-ref": "pkg:cargo/lib-git@0.3.0",
                "name": "lib-git",
                "version": "0.3.0",
                "purl": "pkg:cargo/lib-git@0.3.0",
                "externalReferences": [
                    { "type": "vcs", "url": "https://github.com/acme/lib-git" }
                ],
                "swhid": ["swh:1:rev:0123456789abcdef0123456789abcdef01234567"],
                "properties": [
                    { "name": "ownserp:sbom:producer", "value": "unknown" },
                    { "name": "ownserp:sbom:license", "value": "unknown" },
                    { "name": "ownserp:sbom:hash", "value": "unknown" }
                ],
            },
            {
                "type": "library",
                "bom-ref": "pkg:cargo/serde@1.0.200",
                "name": "serde",
                "version": "1.0.200",
                "purl": "pkg:cargo/serde@1.0.200",
                "hashes": [{
                    "alg": "SHA-256",
                    "content": "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
                }],
                "externalReferences": [{
                    "type": "distribution",
                    "url": "https://static.crates.io/crates/serde/serde-1.0.200.crate"
                }],
                "properties": [
                    { "name": "ownserp:sbom:producer", "value": "unknown" },
                    { "name": "ownserp:sbom:license", "value": "unknown" }
                ],
            }
        ]);
        let dependencies = json!([
            { "ref": "pkg:cargo/lib-git@0.3.0", "dependsOn": [] },
            {
                "ref": "pkg:cargo/ownserp@2.0.0",
                "dependsOn": ["pkg:cargo/lib-git@0.3.0", "pkg:cargo/serde@1.0.200"]
            },
            { "ref": "pkg:cargo/serde@1.0.200", "dependsOn": [] }
        ]);
        assert_eq!(
            document,
            json!({
                "bomFormat": "CycloneDX",
                "specVersion": "1.6",
                "serialNumber": "",
                "version": 1,
                "metadata": metadata,
                "components": components,
                "dependencies": dependencies,
            })
        );
    }

    #[test]
    fn the_serial_number_is_a_version_eight_uuid_of_the_content() {
        assert_eq!(
            serial_number(b""),
            "urn:uuid:6c62272e-07bb-8142-a2b8-21756295c58d"
        );
        assert_eq!(
            serial_number(b"a"),
            "urn:uuid:d228cb69-6f1a-8caf-b891-2b704e4a8964"
        );
        let first = elements_document("2023-11-14T22:13:20Z");
        let repeat = elements_document("2023-11-14T22:13:20Z");
        let later = elements_document("2023-11-14T22:13:21Z");
        assert_eq!(first["serialNumber"], repeat["serialNumber"]);
        assert_ne!(first["serialNumber"], later["serialNumber"]);
    }

    #[test]
    fn an_author_without_a_name_and_a_short_commit_are_not_claimed() {
        assert_eq!(contact("<ada@example.com>"), None);
        assert_eq!(contact("  "), None);
        assert_eq!(contact("Ada <>"), Some(json!({ "name": "Ada" })));
        assert_eq!(
            commit_identifier("git+https://github.com/acme/lib-git#abc123"),
            None
        );
        assert_eq!(
            commit_identifier("registry+https://github.com/rust-lang/crates.io-index"),
            None
        );
    }

    #[test]
    fn every_dependency_reference_is_a_declared_component() {
        let document = document();
        let mut known: BTreeSet<String> = document["components"]
            .as_array()
            .expect("components")
            .iter()
            .map(|component| component["bom-ref"].as_str().expect("ref").to_owned())
            .collect();
        known.insert("pkg:cargo/ownserp@2.0.0".to_owned());
        let dependencies = document["dependencies"].as_array().expect("dependencies");
        assert_eq!(dependencies.len(), known.len());
        for dependency in dependencies {
            assert!(known.contains(dependency["ref"].as_str().expect("ref")));
            for target in dependency["dependsOn"].as_array().expect("targets") {
                assert!(known.contains(target.as_str().expect("target")), "{target}");
            }
        }
        let root = dependencies
            .iter()
            .find(|dependency| dependency["ref"] == json!("pkg:cargo/ownserp@2.0.0"))
            .expect("root");
        assert_eq!(
            root["dependsOn"],
            json!([
                "pkg:cargo/lib-git@0.3.0",
                "pkg:cargo/ownserp-core@2.0.0",
                "pkg:cargo/serde@1.0.200"
            ])
        );
    }

    #[test]
    fn the_same_input_gives_byte_identical_output() {
        let first = render(&document()).expect("first");
        let second = render(&document()).expect("second");
        assert_eq!(first, second);
        let reordered: String = {
            let mut blocks: Vec<&str> = LOCK.split("[[package]]").skip(1).collect();
            blocks.reverse();
            format!("version = 4\n[[package]]{}", blocks.join("[[package]]"))
        };
        let shuffled = build_document(&reordered, &members(), "2023-11-14T22:13:20Z")
            .expect("reordered document");
        assert_eq!(render(&shuffled).expect("shuffled"), first);
        assert!(first.ends_with(b"}\n"));
    }

    #[test]
    fn a_lockfile_from_another_workspace_is_refused() {
        let others = vec![member("elsewhere", "1.0.0")];
        let error = build_document(LOCK, &others, "1970-01-01T00:00:00Z").expect_err("refused");
        assert!(error.to_string().contains("no ownserp package"), "{error}");
        let stale = vec![member("ownserp", "1.0.0")];
        let error = build_document(LOCK, &stale, "1970-01-01T00:00:00Z").expect_err("refused");
        assert!(error.to_string().contains("ownserp 1.0.0"), "{error}");
    }

    #[test]
    fn a_workspace_without_this_crate_or_at_another_version_is_a_usage_error() {
        let lockfile = Path::new("/src/Cargo.lock");
        for (members, version, expected) in [
            (
                vec![member("elsewhere", "1.0.0")],
                "2.0.0",
                "no ownserp package",
            ),
            (members(), "9.9.9", "this binary is ownserp 9.9.9"),
        ] {
            let error = check_root(&members, version, lockfile).expect_err("refused");
            let exit = error.downcast_ref::<CommandExit>().expect("exit");
            assert_eq!(exit.code, 2);
            let message = exit.message.as_deref().unwrap_or_default();
            assert!(message.contains(expected), "{message}");
            assert!(message.contains("--lockfile"), "{message}");
        }
        assert!(check_root(&members(), "2.0.0", lockfile).is_ok());
    }

    #[test]
    fn every_workspace_and_lock_file_refusal_is_a_usage_error() {
        let root = scratch_folder("sbom", "refusals");
        std::fs::write(root.join("Cargo.toml"), "[workspace]\n").expect("manifest");
        let empty = workspace_members(&root).expect_err("no package");
        let unsupported = expand_pattern(&root, "crates/a?p").expect_err("pattern");
        let unlisted = build_document(
            "version = 4\n",
            &[member("ownserp", "2.0.0")],
            "1970-01-01T00:00:00Z",
        )
        .context("building the bill of materials")
        .expect_err("unlisted");
        for (error, expected) in [
            (
                empty,
                "names no package; pass --lockfile with the Cargo.lock of an ownserp checkout",
            ),
            (unsupported, "is not supported"),
            (unlisted, "does not list ownserp 2.0.0"),
        ] {
            let exit = error.downcast_ref::<CommandExit>().expect("exit");
            assert_eq!(exit.code, 2, "{expected}");
            let message = exit.message.as_deref().unwrap_or_default();
            assert!(message.contains(expected), "{message}");
        }
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn the_timestamp_follows_source_date_epoch() {
        assert_eq!(timestamp(Some("0")).expect("zero"), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(Some("")).expect("empty").len(), 20);
        assert_eq!(
            timestamp(Some("1700000000")).expect("epoch"),
            "2023-11-14T22:13:20Z"
        );
        assert_eq!(
            timestamp(Some("951782400")).expect("leap day"),
            "2000-02-29T00:00:00Z"
        );
        for bad in ["soon", "-5", "1.5", "999999999999999"] {
            let error = timestamp(Some(bad)).expect_err("refused");
            let exit = error.downcast_ref::<CommandExit>().expect("exit");
            assert_eq!(exit.code, 2);
            let message = exit.message.as_deref().unwrap_or_default();
            assert!(message.contains("SOURCE_DATE_EPOCH"), "{message}");
        }
        let now = timestamp(None).expect("now");
        assert_eq!(now.len(), 20);
        assert!(now.ends_with('Z'));
    }

    #[test]
    fn a_package_reference_keeps_the_cargo_shape() {
        assert_eq!(purl("serde_json", "1.0.0"), "pkg:cargo/serde_json@1.0.0");
        assert_eq!(
            purl("toml", "1.2.3+spec-1.1.0"),
            "pkg:cargo/toml@1.2.3%2Bspec-1.1.0"
        );
    }

    #[test]
    fn a_member_pattern_expands_to_its_folders() {
        let root = scratch_folder("sbom", "patterns");
        std::fs::create_dir_all(root.join("crates/app")).expect("app");
        std::fs::write(root.join("crates/app/Cargo.toml"), "").expect("manifest");
        std::fs::create_dir_all(root.join("crates/notes")).expect("plain folder");
        assert!(expand_pattern(&root, ".").expect("dot").is_empty());
        assert_eq!(
            expand_pattern(&root, "tools/helper").expect("plain"),
            vec![root.join("tools/helper")]
        );
        assert_eq!(
            expand_pattern(&root, "crates/*").expect("glob"),
            vec![root.join("crates/app")]
        );
        let error = expand_pattern(&root, "crates/a?p").expect_err("unsupported");
        assert!(error.to_string().contains("crates/a?p"), "{error}");
        let error = expand_pattern(&root, "absent/*").expect_err("missing parent");
        assert!(error.to_string().contains("listing"), "{error}");
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn workspace_members_read_inherited_fields_and_globs() {
        let root = scratch_folder("sbom", "members");
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\", \"tools/helper\"]\nexclude = [\"crates/skip\"]\n\n[workspace.package]\nversion = \"3.1.0\"\nlicense = \"MIT\"\nauthors = [\"Ada Lovelace <ada@example.com>\"]\n",
        )
        .expect("root manifest");
        for (folder, manifest) in [
            (
                "crates/app",
                "[package]\nname = \"app\"\nversion.workspace = true\nlicense.workspace = true\nauthors.workspace = true\ndescription = \"app\"\n",
            ),
            (
                "crates/skip",
                "[package]\nname = \"skip\"\nversion = \"0.1.0\"\n",
            ),
            (
                "tools/helper",
                "[package]\nname = \"helper\"\nversion = \"0.2.0\"\nauthors = [\"Grace Hopper\"]\n",
            ),
        ] {
            std::fs::create_dir_all(root.join(folder)).expect("folder");
            std::fs::write(root.join(folder).join("Cargo.toml"), manifest).expect("manifest");
        }
        std::fs::create_dir_all(root.join("crates/notes")).expect("plain folder");
        let members = workspace_members(&root).expect("members");
        assert_eq!(
            members,
            vec![
                Member {
                    authors: vec!["Ada Lovelace <ada@example.com>".to_owned()],
                    license: Some("MIT".to_owned()),
                    description: Some("app".to_owned()),
                    ..member("app", "3.1.0")
                },
                Member {
                    authors: vec!["Grace Hopper".to_owned()],
                    ..member("helper", "0.2.0")
                },
            ]
        );
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn this_workspace_produces_a_document_rooted_at_the_binary() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let members = workspace_members(&root).expect("members");
        let lock = std::fs::read_to_string(root.join("Cargo.lock")).expect("lock");
        let document = build_document(&lock, &members, "1970-01-01T00:00:00Z").expect("document");
        assert_eq!(
            document["metadata"]["component"]["purl"],
            json!(format!("pkg:cargo/ownserp@{}", env!("CARGO_PKG_VERSION")))
        );
        let components = document["components"].as_array().expect("components");
        assert!(
            components
                .iter()
                .any(|component| component["name"] == json!("ownserp-core"))
        );
        assert!(
            components
                .iter()
                .any(|component| component["name"] == json!("serde"))
        );
        assert!(
            components
                .iter()
                .any(|component| component["name"] == json!("reqwest"))
        );
        assert!(
            components
                .iter()
                .all(|component| component["name"] != json!("wiremock"))
        );
    }

    const CLOSURE_LOCK: &str = r#"
version = 4

[[package]]
name = "ownserp"
version = "2.0.0"
dependencies = ["ownserp-core", "wiremock", "insta"]

[[package]]
name = "ownserp-core"
version = "2.0.0"
dependencies = ["reqwest", "cc", "libc", "wiremock", "proptest"]

[[package]]
name = "reqwest"
version = "0.13.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = ["http"]

[[package]]
name = "http"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "cc"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "libc"
version = "0.2.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "wiremock"
version = "0.6.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = ["deadpool", "http"]

[[package]]
name = "deadpool"
version = "0.12.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "insta"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "proptest"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
"#;

    #[test]
    fn dev_dependencies_stay_out_of_the_bill_of_materials() {
        let root = scratch_folder("sbom", "closure");
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"2.0.0\"\n\n[workspace.dependencies]\nhttp-client = { package = \"reqwest\", version = \"0.13\" }\n",
        )
        .expect("root manifest");
        for (folder, manifest) in [
            (
                "crates/ownserp",
                "[package]\nname = \"ownserp\"\nversion.workspace = true\n\n[dependencies]\nownserp-core = { path = \"../ownserp-core\" }\n\n[dev-dependencies]\nwiremock = \"0.6\"\ninsta = \"1\"\n",
            ),
            (
                "crates/ownserp-core",
                "[package]\nname = \"ownserp-core\"\nversion.workspace = true\n\n[dependencies]\nhttp-client.workspace = true\n\n[build-dependencies]\ncc = \"1\"\n\n[target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\n\n[dev-dependencies]\nwiremock = \"0.6\"\nproptest = \"1\"\n",
            ),
        ] {
            std::fs::create_dir_all(root.join(folder)).expect("folder");
            std::fs::write(root.join(folder).join("Cargo.toml"), manifest).expect("manifest");
        }
        let members = workspace_members(&root).expect("members");
        std::fs::remove_dir_all(&root).expect("cleanup");
        let document =
            build_document(CLOSURE_LOCK, &members, "1970-01-01T00:00:00Z").expect("document");
        let components: BTreeSet<&str> = document["components"]
            .as_array()
            .expect("components")
            .iter()
            .filter_map(|component| component["name"].as_str())
            .collect();
        for kept in ["ownserp-core", "reqwest", "http", "cc", "libc"] {
            assert!(
                components.contains(kept),
                "{kept} is missing: {components:?}"
            );
        }
        for dropped in ["wiremock", "deadpool", "insta", "proptest"] {
            assert!(
                !components.contains(dropped),
                "{dropped} is listed: {components:?}"
            );
        }
        let text = document["dependencies"].to_string();
        assert!(!text.contains("wiremock"), "{text}");
        assert!(!text.contains("proptest"), "{text}");
    }

    #[test]
    fn the_flags_parse() {
        #[derive(Debug, Parser)]
        struct Probe {
            #[command(flatten)]
            args: SbomArgs,
        }
        let parsed = Probe::try_parse_from([
            "probe",
            "--lockfile",
            "/src/Cargo.lock",
            "--output",
            "dist/ownserp.cdx.json",
        ])
        .expect("parse");
        assert_eq!(parsed.args.lockfile, Some(PathBuf::from("/src/Cargo.lock")));
        assert_eq!(
            parsed.args.output,
            Some(PathBuf::from("dist/ownserp.cdx.json"))
        );
        let bare = Probe::try_parse_from(["probe"]).expect("parse");
        assert!(bare.args.lockfile.is_none() && bare.args.output.is_none());
        assert!(!bare.args.force);
        let error = Probe::try_parse_from(["probe", "--force"]).expect_err("force alone");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert!(error.to_string().contains("--output"), "{error}");
        let forced =
            Probe::try_parse_from(["probe", "--output", "x.json", "--force"]).expect("parse");
        assert!(forced.args.force);
    }
}
