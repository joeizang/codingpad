//! Script store: the library and pinned folders, plain native files and the
//! single-line `codingpad:` script header.
use serde::{Deserialize, Serialize};
use std::{
    collections::{hash_map::Entry, BTreeMap, HashMap, HashSet, VecDeque},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const HEADER_MARKER: &str = "codingpad:";
pub const MAX_FIND_RESULTS: usize = 200;
pub const MAX_FIND_DEPTH: usize = 12;
pub const MAX_FIND_VISITED_ENTRIES: usize = 20_000;

// Must stay in sync with SCRIPT_LANGUAGES in apps/desktop/src/scriptLanguages.ts.
const SCRIPT_EXTENSIONS: &[&str] = &["py", "cs", "ts", "rs", "sql"];
const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "bin",
    "obj",
    "__pycache__",
    "venv",
];

/// The CodingPad-only settings stored in a script's leading comment line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptHeader {
    /// The original line, unchanged, so saving never rewrites it.
    pub line: String,
    pub settings: BTreeMap<String, String>,
}

/// Read the `codingpad:` header, which follows cargo-script frontmatter when present.
///
/// The header uses a Python `#` comment, a C#/Rust/TypeScript `//` comment,
/// or a SQL `--` comment. Settings are whitespace-separated
/// `key=value` pairs, where a value may be quoted.
pub fn parse_header(source: &str) -> Option<ScriptHeader> {
    let source = match crate::rust::frontmatter(source) {
        Ok((_, range)) if !range.is_empty() => source[range.end..].trim_start_matches(['\r', '\n']),
        _ => source,
    };
    let first = source.lines().next()?;
    let first = first.strip_prefix('\u{feff}').unwrap_or(first);
    let trimmed = first.trim_start();
    let rest = trimmed
        .strip_prefix('#')
        .or_else(|| trimmed.strip_prefix("//"))
        .or_else(|| trimmed.strip_prefix("--"))?
        .trim_start();
    let settings_text = rest.strip_prefix(HEADER_MARKER)?;
    Some(ScriptHeader {
        line: first.to_string(),
        settings: parse_settings(settings_text),
    })
}

fn parse_settings(text: &str) -> BTreeMap<String, String> {
    let mut settings = BTreeMap::new();
    for token in tokenize(text) {
        let Some((key, value)) = token.split_once('=') else {
            if !token.is_empty() {
                settings.insert(token, String::new());
            }
            continue;
        };
        if !key.is_empty() {
            settings.insert(key.to_string(), value.to_string());
        }
    }
    settings
}

// Split on whitespace while keeping quoted values together.
fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quote: Option<char> = None;
    for character in text.chars() {
        match quote {
            Some(open) if character == open => quote = None,
            Some(_) => token.push(character),
            None if character == '"' || character == '\'' => quote = Some(character),
            None if character.is_whitespace() => {
                if !token.is_empty() {
                    tokens.push(std::mem::take(&mut token));
                }
            }
            None => token.push(character),
        }
    }
    if !token.is_empty() {
        tokens.push(token);
    }
    tokens
}

/// The sidebar's stored locations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibrarySettings {
    pub library_path: String,
    #[serde(default)]
    pub pinned_folders: Vec<String>,
}

impl LibrarySettings {
    pub fn new(library_path: impl Into<String>) -> Self {
        Self {
            library_path: library_path.into(),
            pinned_folders: Vec::new(),
        }
    }
}

/// The default library folder: `Documents/CodingPad`.
pub fn default_library_path(documents: Option<&Path>) -> PathBuf {
    match documents {
        Some(documents) => documents.join("CodingPad"),
        None => PathBuf::from("CodingPad"),
    }
}

/// Load settings, falling back to a fresh default when the file is absent or
/// unreadable. A missing library is not an error: the caller creates it.
pub fn load_settings(path: &Path, default_library: &Path) -> LibrarySettings {
    let settings = fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<LibrarySettings>(&text).ok());
    let mut settings =
        settings.unwrap_or_else(|| LibrarySettings::new(default_library.to_string_lossy()));
    if settings.library_path.trim().is_empty() {
        settings.library_path = default_library.to_string_lossy().into_owned();
    }
    let mut seen = HashSet::new();
    let library_path = settings.library_path.clone();
    settings.pinned_folders.retain(|folder| {
        !folder.trim().is_empty() && folder != &library_path && seen.insert(folder.clone())
    });
    settings
}

/// Write through a temporary file in the destination folder, then rename it
/// over the original so a crash or full disk cannot leave a truncated file.
fn save_destination(path: &Path) -> PathBuf {
    // Follow symlinks so saving a linked script updates its target instead of
    // replacing the link with a regular file. A dangling link is resolved by
    // hand, so saving creates the missing target and keeps the link.
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let Ok(target) = fs::read_link(path) else {
                return path.to_path_buf();
            };
            let target = if target.is_absolute() {
                target
            } else {
                path.parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."))
                    .join(target)
            };
            fs::canonicalize(&target).unwrap_or(target)
        }
        _ => fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
    }
}

fn write_atomic(path: &Path, contents: &[u8]) -> Result<(), String> {
    let destination = save_destination(path);
    let permissions = fs::metadata(&destination)
        .ok()
        .map(|metadata| metadata.permissions());
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create {}: {error}", parent.display()))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("Could not create a temporary file: {error}"))?;
    temp.write_all(contents)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|error| format!("Could not write {}: {error}", path.display()))?;
    // Keep the previous mode (including an executable bit) instead of the
    // 0600 temporary file's mode.
    if let Some(permissions) = permissions {
        temp.as_file()
            .set_permissions(permissions)
            .map_err(|error| {
                format!(
                    "Could not preserve permissions on {}: {error}",
                    path.display()
                )
            })?;
    }
    temp.persist(&destination)
        .map_err(|error| format!("Could not save {}: {}", path.display(), error.error))?;
    Ok(())
}

fn backup_corrupt_settings(path: &Path) {
    if let Ok(bytes) = fs::read(path) {
        if serde_json::from_slice::<LibrarySettings>(&bytes).is_err() {
            let mut backup = path.as_os_str().to_os_string();
            backup.push(".bak");
            let _ = fs::copy(path, PathBuf::from(backup));
        }
    }
}

pub fn save_settings(path: &Path, settings: &LibrarySettings) -> Result<(), String> {
    if settings.library_path.trim().is_empty() {
        return Err("The library folder cannot be empty".into());
    }
    let text = serde_json::to_string_pretty(settings)
        .map_err(|error| format!("Could not encode settings: {error}"))?;
    backup_corrupt_settings(path);
    write_atomic(path, text.as_bytes())
}

/// One directory entry for the sidebar tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

/// List a folder for the sidebar: directories first, then files, both sorted
/// case-insensitively. Hidden entries are skipped.
pub fn list_folder(path: &Path) -> Result<Vec<FolderEntry>, String> {
    let read = fs::read_dir(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    let mut entries: Vec<FolderEntry> = read
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let is_dir = entry.file_type().ok()?.is_dir();
            Some(FolderEntry {
                name,
                path: entry.path().to_string_lossy().into_owned(),
                is_dir,
            })
        })
        .collect();
    entries.sort_by(|left, right| {
        right
            .is_dir
            .cmp(&left.is_dir)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    Ok(entries)
}

/// One script matched by `find_scripts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptMatch {
    pub name: String,
    pub path: String,
    pub folder: String,
}

/// Results from recursively searching roots for script file names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindScriptsResult {
    pub matches: Vec<ScriptMatch>,
    pub truncated: bool,
    #[serde(default)]
    pub stopped_early: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub aborted: bool,
}

impl FindScriptsResult {
    fn empty() -> Self {
        Self {
            matches: Vec::new(),
            truncated: false,
            stopped_early: false,
            warnings: Vec::new(),
            aborted: false,
        }
    }

    pub fn aborted() -> Self {
        Self {
            aborted: true,
            ..Self::empty()
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RankedMatch {
    rank: u8,
    lower_name: String,
    lower_path: String,
    item: ScriptMatch,
}

impl Ord for RankedMatch {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Ascending order puts the best match first (smallest) and the worst match
        // at the top of a BinaryHeap so we can keep only the top `max_results`.
        self.rank
            .cmp(&other.rank)
            .then_with(|| self.lower_name.cmp(&other.lower_name))
            .then_with(|| self.lower_path.cmp(&other.lower_path))
    }
}

impl PartialOrd for RankedMatch {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn match_rank(lower_name: &str, needle: &str) -> Option<u8> {
    let lower_stem = Path::new(lower_name)
        .file_stem()
        .and_then(|stem| stem.to_str());
    if lower_name == needle || lower_stem == Some(needle) {
        Some(0)
    } else if lower_name.starts_with(needle) {
        Some(1)
    } else if lower_name.contains(needle) {
        Some(2)
    } else {
        None
    }
}

fn is_script_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            SCRIPT_EXTENSIONS
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
}

fn is_skipped_dir(name: &str) -> bool {
    name.starts_with('.')
        || SKIPPED_DIRS
            .iter()
            .any(|skipped| name.eq_ignore_ascii_case(skipped))
}

fn root_label(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

fn display_folder(root: &Path, label: &str, file: &Path) -> String {
    let Some(parent) = file.parent() else {
        return label.to_string();
    };
    let Ok(relative) = parent.strip_prefix(root) else {
        return label.to_string();
    };
    let parts: Vec<String> = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        label.to_string()
    } else {
        format!("{label}/{}", parts.join("/"))
    }
}

/// Walk `roots` recursively and match script file names containing `query`
/// (case-insensitive). Skips hidden entries and common heavy directories,
/// skips non-UTF-8 names, caps recursion depth and visited entries, and ranks
/// exact/prefix/substring matches before applying the result cap.
pub fn find_scripts(roots: &[PathBuf], query: &str) -> Result<FindScriptsResult, String> {
    find_scripts_with_limits(
        roots,
        query,
        MAX_FIND_RESULTS,
        MAX_FIND_DEPTH,
        MAX_FIND_VISITED_ENTRIES,
        || false,
    )
}

/// Same as `find_scripts`, tracking monotonic request sequence numbers in
/// `latest_seq`. Registers `request_seq` via `fetch_max` so an older request
/// arriving late can never cancel a newer one, and aborts promptly if
/// `latest_seq` advances past `request_seq`.
pub fn find_scripts_cancellable(
    roots: &[PathBuf],
    query: &str,
    latest_seq: &AtomicU64,
    request_seq: u64,
) -> Result<FindScriptsResult, String> {
    latest_seq.fetch_max(request_seq, Ordering::SeqCst);
    find_scripts_with_limits(
        roots,
        query,
        MAX_FIND_RESULTS,
        MAX_FIND_DEPTH,
        MAX_FIND_VISITED_ENTRIES,
        || latest_seq.load(Ordering::Acquire) > request_seq,
    )
}

fn find_scripts_with_limits(
    roots: &[PathBuf],
    query: &str,
    max_results: usize,
    max_depth: usize,
    max_visited_entries: usize,
    should_abort: impl Fn() -> bool,
) -> Result<FindScriptsResult, String> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() || roots.is_empty() || max_results == 0 {
        return Ok(FindScriptsResult::empty());
    }
    if should_abort() {
        return Ok(FindScriptsResult::aborted());
    }

    let mut queue: VecDeque<(PathBuf, PathBuf, String, usize)> = VecDeque::new();
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut best_by_file: HashMap<PathBuf, RankedMatch> = HashMap::new();

    for root in roots {
        if root.as_os_str().is_empty() {
            continue;
        }
        let key = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if seen_dirs.insert(key) {
            queue.push_back((root.clone(), root.clone(), root_label(root), 0));
        }
    }

    let mut truncated = false;
    let mut stopped_early = false;
    let mut visited_entries = 0usize;
    let mut readable_roots = 0usize;
    let mut first_root_error: Option<String> = None;
    let mut warnings: Vec<String> = Vec::new();

    'walk: while let Some((dir, root, label, depth)) = queue.pop_front() {
        if should_abort() {
            return Ok(FindScriptsResult::aborted());
        }
        let read = match fs::read_dir(&dir) {
            Ok(read) => {
                if depth == 0 {
                    readable_roots += 1;
                }
                read
            }
            Err(error) => {
                if depth == 0 {
                    if first_root_error.is_none() {
                        first_root_error =
                            Some(format!("Could not search {}: {error}", dir.display()));
                    }
                    warnings.push(format!("Couldn't search {label}"));
                }
                continue;
            }
        };

        let mut entries: Vec<(fs::DirEntry, String)> = Vec::new();
        let mut hit_budget = false;
        for entry in read {
            if should_abort() {
                return Ok(FindScriptsResult::aborted());
            }
            if visited_entries >= max_visited_entries {
                hit_budget = true;
                break;
            }
            visited_entries += 1;
            let Ok(entry) = entry else {
                continue;
            };
            // Skip entries with non-UTF-8 file names so we never return a
            // lossy path that `read_script` cannot open.
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            entries.push((entry, name));
        }

        entries.sort_by_key(|left| left.1.to_lowercase());

        for (entry, name) in entries {
            if should_abort() {
                return Ok(FindScriptsResult::aborted());
            }
            if name.starts_with('.') {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            // Match `list_folder`: do not traverse symlinked directories.
            if file_type.is_dir() {
                if depth < max_depth && !is_skipped_dir(&name) {
                    let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                    if seen_dirs.insert(key) {
                        queue.push_back((path, root.clone(), label.clone(), depth + 1));
                    }
                }
                continue;
            }
            let is_file = file_type.is_file()
                || (file_type.is_symlink() && fs::metadata(&path).is_ok_and(|m| m.is_file()));
            if !is_file || !is_script_extension(&path) {
                continue;
            }
            let lower_name = name.to_lowercase();
            let Some(rank) = match_rank(&lower_name, &needle) else {
                continue;
            };
            let Some(path_str) = path.to_str() else {
                continue;
            };
            let file_key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let folder = display_folder(&root, &label, &path);
            let candidate = RankedMatch {
                rank,
                lower_name,
                lower_path: path_str.to_lowercase(),
                item: ScriptMatch {
                    name,
                    path: path_str.to_owned(),
                    folder,
                },
            };
            match best_by_file.entry(file_key) {
                Entry::Vacant(slot) => {
                    slot.insert(candidate);
                }
                Entry::Occupied(mut slot) => {
                    if candidate < *slot.get() {
                        slot.insert(candidate);
                    }
                }
            }
        }

        if hit_budget {
            stopped_early = true;
            truncated = true;
            break 'walk;
        }
    }

    if readable_roots == 0 {
        if let Some(error) = first_root_error {
            return Err(error);
        }
    }

    let mut ranked: Vec<RankedMatch> = best_by_file.into_values().collect();
    if ranked.len() > max_results {
        truncated = true;
        ranked.select_nth_unstable(max_results);
        ranked.truncate(max_results);
    }
    ranked.sort();
    let matches = ranked.into_iter().map(|entry| entry.item).collect();

    Ok(FindScriptsResult {
        matches,
        truncated,
        stopped_early,
        warnings,
        aborted: false,
    })
}

/// A script read from disk, with its parsed header.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptFile {
    pub path: String,
    pub name: String,
    pub source: String,
}

fn script_file(path: &Path, source: String) -> ScriptFile {
    ScriptFile {
        path: path.to_string_lossy().into_owned(),
        name: path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned()),
        source,
    }
}

pub fn read_script(path: &Path) -> Result<ScriptFile, String> {
    let source = fs::read_to_string(path)
        .map_err(|error| format!("Could not open {}: {error}", path.display()))?;
    Ok(script_file(path, source))
}

/// Write a plain native file exactly as edited. The header line is part of the
/// source, so it is preserved untouched.
pub fn write_script(path: &Path, source: &str) -> Result<ScriptFile, String> {
    write_atomic(path, source.as_bytes())?;
    Ok(script_file(path, source.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    type ExpectedHeader = (&'static str, &'static [(&'static str, &'static str)]);
    type HeaderExample = (&'static str, Option<ExpectedHeader>);

    // Keep this example set in sync with apps/desktop/src/library.test.ts so
    // the Rust and TypeScript header parsers cannot drift.
    fn parser_examples() -> Vec<HeaderExample> {
        vec![
            (
                "# codingpad: connection=northwind\nprint(1)\n",
                Some((
                    "# codingpad: connection=northwind",
                    &[("connection", "northwind")],
                )),
            ),
            (
                "-- codingpad: connection=northwind\nSELECT 1\n",
                Some((
                    "-- codingpad: connection=northwind",
                    &[("connection", "northwind")],
                )),
            ),
            (
                "// codingpad: connection=\"north wind\" theme=dark\n",
                Some((
                    "// codingpad: connection=\"north wind\" theme=dark",
                    &[("connection", "north wind"), ("theme", "dark")],
                )),
            ),
            (
                "\u{feff}  # codingpad: readOnly\r\n",
                Some(("  # codingpad: readOnly", &[("readOnly", "")])),
            ),
            (
                "  // codingpad: a=1  b='two words'\n",
                Some((
                    "  // codingpad: a=1  b='two words'",
                    &[("a", "1"), ("b", "two words")],
                )),
            ),
            ("print(1)\n# codingpad: connection=one\n", None),
            (
                "#!/usr/bin/env -S cargo +nightly -Zscript\n---cargo\n[dependencies]\n---\n// codingpad: connection=shop\nfn main() {}",
                Some(("// codingpad: connection=shop", &[("connection", "shop")])),
            ),
            ("# a normal comment\n", None),
            ("", None),
        ]
    }

    #[test]
    fn python_and_typescript_header_parsers_share_these_examples() {
        for (source, expected) in parser_examples() {
            match (parse_header(source), expected) {
                (None, None) => {}
                (Some(header), Some((line, settings))) => {
                    assert_eq!(header.line, line);
                    let actual: Vec<_> = header
                        .settings
                        .iter()
                        .map(|(key, value)| (key.as_str(), value.as_str()))
                        .collect();
                    assert_eq!(actual, settings);
                }
                (actual, expected) => {
                    panic!("header mismatch for {source:?}: {actual:?} != {expected:?}")
                }
            }
        }
    }

    #[test]
    fn round_trips_a_script_without_touching_its_header() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("example.py");
        let source = "# codingpad: connection=northwind\nprint('hi')\n";
        let written = write_script(&path, source).unwrap();
        assert_eq!(
            parse_header(&written.source).unwrap().line,
            "# codingpad: connection=northwind"
        );
        let read = read_script(&path).unwrap();
        assert_eq!(read.source, source);
        assert_eq!(parse_header(&read.source), parse_header(source));
        let names: Vec<_> = list_folder(directory.path())
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(names, vec!["example.py"]);
    }

    #[cfg(unix)]
    #[test]
    fn write_script_preserves_permissions_and_follows_symlinks() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempdir().unwrap();
        let executable = directory.path().join("run.py");
        fs::write(&executable, "old").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        write_script(&executable, "new").unwrap();
        assert_eq!(
            fs::metadata(&executable).unwrap().permissions().mode() & 0o777,
            0o755
        );

        let target = directory.path().join("target.py");
        fs::write(&target, "old").unwrap();
        let link = directory.path().join("link.py");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write_script(&link, "new").unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
    }

    #[test]
    fn settings_default_when_missing_and_round_trip() {
        let directory = tempdir().unwrap();
        let config = directory.path().join("settings.json");
        let default_library = directory.path().join("CodingPad");
        let defaults = load_settings(&config, &default_library);
        assert_eq!(defaults.library_path, default_library.to_string_lossy());

        let saved = LibrarySettings {
            library_path: "/scripts".into(),
            pinned_folders: vec!["/one".into(), "/one".into(), "".into(), "/two".into()],
        };
        save_settings(&config, &saved).unwrap();
        let loaded = load_settings(&config, &default_library);
        assert_eq!(loaded.library_path, "/scripts");
        assert_eq!(loaded.pinned_folders, vec!["/one", "/two"]);
    }

    #[test]
    fn removes_pins_that_point_at_the_library() {
        let directory = tempdir().unwrap();
        let config = directory.path().join("settings.json");
        let saved = LibrarySettings {
            library_path: "/scripts".into(),
            pinned_folders: vec!["/scripts".into(), "/other".into()],
        };
        save_settings(&config, &saved).unwrap();
        let loaded = load_settings(&config, &directory.path().join("CodingPad"));
        assert_eq!(loaded.pinned_folders, vec!["/other"]);
    }

    #[test]
    fn backs_up_a_corrupt_settings_file_before_replacing_it() {
        let directory = tempdir().unwrap();
        let config = directory.path().join("settings.json");
        fs::write(&config, "{ not json").unwrap();
        save_settings(&config, &LibrarySettings::new("/scripts")).unwrap();
        let backup = format!("{}.bak", config.display());
        assert_eq!(fs::read_to_string(backup).unwrap(), "{ not json");
        assert_eq!(
            load_settings(&config, &directory.path().join("CodingPad")).library_path,
            "/scripts"
        );
    }

    #[test]
    fn lists_directories_before_files_and_skips_hidden_entries() {
        let directory = tempdir().unwrap();
        fs::create_dir(directory.path().join("zeta")).unwrap();
        fs::create_dir(directory.path().join("Alpha")).unwrap();
        fs::write(directory.path().join("b.py"), "").unwrap();
        fs::write(directory.path().join("A.py"), "").unwrap();
        fs::write(directory.path().join(".hidden"), "").unwrap();

        let entries = list_folder(directory.path()).unwrap();
        let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["Alpha", "zeta", "A.py", "b.py"]);
        assert!(entries[0].is_dir);
        assert!(!entries[2].is_dir);
    }

    #[test]
    fn empty_library_paths_are_rejected() {
        let directory = tempdir().unwrap();
        let settings = LibrarySettings::new("  ");
        assert!(save_settings(&directory.path().join("settings.json"), &settings).is_err());
    }

    #[test]
    fn find_scripts_walks_roots_filters_extensions_and_skips_heavy_and_hidden_dirs() {
        let library = tempdir().unwrap();
        let pinned = tempdir().unwrap();

        fs::write(library.path().join("revenue.py"), "").unwrap();
        fs::write(library.path().join("README.md"), "").unwrap();
        fs::write(library.path().join(".hidden_revenue.py"), "").unwrap();
        let reports_q1 = library.path().join("reports").join("q1");
        fs::create_dir_all(&reports_q1).unwrap();
        fs::write(reports_q1.join("Revenue_Summary.SQL"), "").unwrap();

        for skipped in [
            "node_modules",
            "target",
            ".git",
            "bin",
            "obj",
            ".venv",
            "__pycache__",
        ] {
            fs::create_dir_all(library.path().join(skipped)).unwrap();
            fs::write(library.path().join(skipped).join("revenue.py"), "").unwrap();
        }

        let metrics = pinned.path().join("metrics");
        fs::create_dir_all(&metrics).unwrap();
        fs::write(metrics.join("rev_check.rs"), "").unwrap();
        fs::write(metrics.join("rev_notes.txt"), "").unwrap();
        fs::write(pinned.path().join("parse_rev.cs"), "").unwrap();
        fs::write(pinned.path().join("fetch_rev.ts"), "").unwrap();

        let result = find_scripts(
            &[library.path().to_path_buf(), pinned.path().to_path_buf()],
            "REV",
        )
        .unwrap();
        assert!(!result.truncated);
        let names: Vec<_> = result.matches.iter().map(|m| m.name.as_str()).collect();
        // Prefix matches sort first, then substring matches, all case-insensitively.
        assert_eq!(
            names,
            vec![
                "rev_check.rs",
                "revenue.py",
                "Revenue_Summary.SQL",
                "fetch_rev.ts",
                "parse_rev.cs",
            ]
        );
        let summary = result
            .matches
            .iter()
            .find(|m| m.name == "Revenue_Summary.SQL")
            .unwrap();
        assert!(summary.folder.ends_with("/reports/q1"));
    }

    #[test]
    fn find_scripts_caps_results_and_depth_and_deduplicates_overlapping_roots() {
        let root = tempdir().unwrap();
        let nested = root.path().join("sub");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("alpha.py"), "").unwrap();

        // Overlapping roots should not return duplicate matches.
        let dedup = find_scripts(&[root.path().to_path_buf(), nested.clone()], "alpha").unwrap();
        assert_eq!(dedup.matches.len(), 1);
        assert!(!dedup.truncated);

        // Depth limit excludes files deeper than max_depth.
        let shallow_dir = root.path().join("d1").join("d2");
        let deep = shallow_dir.join("d3");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("deep_script.py"), "").unwrap();
        fs::write(shallow_dir.join("shallow_script.py"), "").unwrap();
        let bounded = find_scripts_with_limits(
            &[root.path().to_path_buf()],
            "script",
            50,
            2,
            MAX_FIND_VISITED_ENTRIES,
            || false,
        )
        .unwrap();
        let names: Vec<_> = bounded.matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["shallow_script.py"]);

        // Result cap sets truncated = true and returns at most max_results.
        for i in 0..5 {
            fs::write(root.path().join(format!("batch_{i}.py")), "").unwrap();
        }
        let capped = find_scripts_with_limits(
            &[root.path().to_path_buf()],
            "batch",
            3,
            4,
            MAX_FIND_VISITED_ENTRIES,
            || false,
        )
        .unwrap();
        assert_eq!(capped.matches.len(), 3);
        assert!(capped.truncated);
        assert!(!capped.stopped_early);
    }

    #[test]
    fn find_scripts_ranks_exact_and_prefix_before_applying_result_cap() {
        let root = tempdir().unwrap();
        // Create 205 root-level substring matches that the BFS encounters first.
        for i in 0..205 {
            fs::write(root.path().join(format!("a{i:03}_needle.py")), "").unwrap();
        }
        // Nested exact and prefix matches discovered after the first 200 substrings.
        let nested_a = root.path().join("z_nested").join("a");
        let nested_b = root.path().join("z_nested").join("b");
        fs::create_dir_all(&nested_a).unwrap();
        fs::create_dir_all(&nested_b).unwrap();
        fs::write(nested_b.join("needle.py"), "").unwrap();
        fs::write(nested_a.join("needle.py"), "").unwrap();
        fs::write(nested_a.join("needle_extra.py"), "").unwrap();

        let result = find_scripts(&[root.path().to_path_buf()], "needle").unwrap();
        assert_eq!(result.matches.len(), MAX_FIND_RESULTS);
        assert!(result.truncated);
        assert!(!result.stopped_early);

        // Exact matches come first (ties broken by path), then prefix, then substrings.
        assert_eq!(result.matches[0].name, "needle.py");
        assert!(Path::new(&result.matches[0].path)
            .ends_with(Path::new("z_nested").join("a").join("needle.py")));
        assert_eq!(result.matches[1].name, "needle.py");
        assert!(Path::new(&result.matches[1].path)
            .ends_with(Path::new("z_nested").join("b").join("needle.py")));
        assert_eq!(result.matches[2].name, "needle_extra.py");
        assert_eq!(result.matches[3].name, "a000_needle.py");
    }

    #[cfg(unix)]
    #[test]
    fn find_scripts_deduplicates_canonical_files_keeping_best_ranked_alias() {
        let root = tempdir().unwrap();
        for i in 0..203 {
            fs::write(root.path().join(format!("a{i:03}_needle.py")), "").unwrap();
        }
        let nested = root.path().join("nested");
        fs::create_dir_all(&nested).unwrap();
        let target = nested.join("needle.py");
        fs::write(&target, "print('exact')\n").unwrap();
        // Root-level substring symlink is visited earlier in BFS than `nested/needle.py`.
        let alias = root.path().join("000_needle.py");
        std::os::unix::fs::symlink(&target, &alias).unwrap();

        let result = find_scripts(&[root.path().to_path_buf()], "needle").unwrap();
        assert_eq!(result.matches.len(), MAX_FIND_RESULTS);
        assert!(result.truncated);
        assert_eq!(result.matches[0].name, "needle.py");
        assert!(Path::new(&result.matches[0].path).ends_with(Path::new("nested").join("needle.py")));
        assert!(!result.matches.iter().any(|m| m.name == "000_needle.py"));
    }

    #[test]
    fn find_scripts_stops_early_when_visited_entry_budget_is_exceeded() {
        let root = tempdir().unwrap();
        for i in 0..12 {
            fs::write(root.path().join(format!("file_{i:02}.py")), "").unwrap();
        }
        let result = find_scripts_with_limits(
            &[root.path().to_path_buf()],
            "file",
            MAX_FIND_RESULTS,
            MAX_FIND_DEPTH,
            5,
            || false,
        )
        .unwrap();
        assert!(result.truncated);
        assert!(result.stopped_early);
        assert!(result.matches.len() <= 5);
    }

    #[test]
    fn find_scripts_aborts_when_generation_counter_advances() {
        let root = tempdir().unwrap();
        for i in 0..10 {
            fs::write(root.path().join(format!("item_{i}.py")), "").unwrap();
        }

        // Pre-superseded request aborts immediately without disturbing the newer sequence.
        let latest_seq = AtomicU64::new(2);
        let superseded =
            find_scripts_cancellable(&[root.path().to_path_buf()], "item", &latest_seq, 1).unwrap();
        assert!(superseded.aborted);
        assert!(superseded.matches.is_empty());
        assert_eq!(latest_seq.load(Ordering::Acquire), 2);

        // An older request arriving after a newer request has started never cancels the newer one.
        let latest_seq = AtomicU64::new(0);
        let newer_first =
            find_scripts_cancellable(&[root.path().to_path_buf()], "item", &latest_seq, 5).unwrap();
        assert!(!newer_first.aborted);
        assert_eq!(newer_first.matches.len(), 10);
        let older_late =
            find_scripts_cancellable(&[root.path().to_path_buf()], "item", &latest_seq, 4).unwrap();
        assert!(older_late.aborted);
        assert!(older_late.matches.is_empty());
        assert_eq!(latest_seq.load(Ordering::Acquire), 5);

        // Advancing the sequence mid-walk aborts the older walk, whereas a lower late sequence does not.
        let counter = AtomicU64::new(2);
        let checks = AtomicU64::new(0);
        let protected = find_scripts_with_limits(
            &[root.path().to_path_buf()],
            "item",
            MAX_FIND_RESULTS,
            MAX_FIND_DEPTH,
            MAX_FIND_VISITED_ENTRIES,
            || {
                if checks.fetch_add(1, Ordering::Relaxed) == 2 {
                    counter.fetch_max(1, Ordering::SeqCst);
                }
                counter.load(Ordering::Acquire) > 2
            },
        )
        .unwrap();
        assert!(!protected.aborted);
        assert_eq!(protected.matches.len(), 10);

        let counter = AtomicU64::new(1);
        let checks = AtomicU64::new(0);
        let mid_walk = find_scripts_with_limits(
            &[root.path().to_path_buf()],
            "item",
            MAX_FIND_RESULTS,
            MAX_FIND_DEPTH,
            MAX_FIND_VISITED_ENTRIES,
            || {
                if checks.fetch_add(1, Ordering::Relaxed) >= 3 {
                    counter.fetch_max(2, Ordering::SeqCst);
                }
                counter.load(Ordering::Acquire) > 1
            },
        )
        .unwrap();
        assert!(mid_walk.aborted);
        assert!(mid_walk.matches.is_empty());
    }

    #[test]
    fn find_scripts_reports_unreadable_roots_and_handles_empty_query() {
        let missing_dir = tempdir().unwrap();
        let missing = missing_dir.path().join("does-not-exist");
        assert!(find_scripts(std::slice::from_ref(&missing), "foo").is_err());

        // Mixed roots: one missing + one readable returns results plus a warning.
        let readable = tempdir().unwrap();
        fs::write(readable.path().join("foo_ok.py"), "").unwrap();
        let mixed = find_scripts(&[missing.clone(), readable.path().to_path_buf()], "foo").unwrap();
        assert_eq!(mixed.matches.len(), 1);
        assert_eq!(mixed.matches[0].name, "foo_ok.py");
        assert_eq!(mixed.warnings, vec!["Couldn't search does-not-exist"]);

        // Mixed roots where the readable root is empty still surfaces the warning.
        let readable_empty = tempdir().unwrap();
        let mixed_empty = find_scripts(
            &[missing.clone(), readable_empty.path().to_path_buf()],
            "foo",
        )
        .unwrap();
        assert!(mixed_empty.matches.is_empty());
        assert_eq!(mixed_empty.warnings, vec!["Couldn't search does-not-exist"]);

        let empty = find_scripts(&[missing], "   ").unwrap();
        assert!(empty.matches.is_empty());
        assert!(!empty.truncated);
    }

    #[cfg(unix)]
    #[test]
    fn find_scripts_skips_non_utf8_file_names() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let root = tempdir().unwrap();
        let invalid = root.path().join(OsStr::from_bytes(b"caf\xe9_latin1.py"));
        fs::write(&invalid, "print(1)\n").unwrap();
        let valid = root.path().join("cafe_utf8.py");
        fs::write(&valid, "print(2)\n").unwrap();

        let result = find_scripts(&[root.path().to_path_buf()], "caf").unwrap();
        let names: Vec<_> = result.matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["cafe_utf8.py"]);
        assert!(fs::metadata(&result.matches[0].path).is_ok());
    }
}
