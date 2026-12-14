//! Script store: the library and pinned folders, plain native files and the
//! single-line `codingpad:` script header.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const HEADER_MARKER: &str = "codingpad:";
pub const MAX_FIND_RESULTS: usize = 200;
pub const MAX_FIND_DEPTH: usize = 12;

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
/// (case-insensitive substring). Skips hidden entries and common heavy
/// directories, and caps both recursion depth and result count.
pub fn find_scripts(roots: &[PathBuf], query: &str) -> Result<FindScriptsResult, String> {
    find_scripts_with_limits(roots, query, MAX_FIND_RESULTS, MAX_FIND_DEPTH)
}

fn find_scripts_with_limits(
    roots: &[PathBuf],
    query: &str,
    max_results: usize,
    max_depth: usize,
) -> Result<FindScriptsResult, String> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() || roots.is_empty() || max_results == 0 {
        return Ok(FindScriptsResult {
            matches: Vec::new(),
            truncated: false,
        });
    }

    let mut queue: VecDeque<(PathBuf, PathBuf, String, usize)> = VecDeque::new();
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();

    for root in roots {
        if root.as_os_str().is_empty() {
            continue;
        }
        let key = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if seen_dirs.insert(key) {
            queue.push_back((root.clone(), root.clone(), root_label(root), 0));
        }
    }

    let mut matches = Vec::new();
    let mut truncated = false;
    let mut readable_roots = 0usize;
    let mut first_root_error: Option<String> = None;

    'walk: while let Some((dir, root, label, depth)) = queue.pop_front() {
        let read = match fs::read_dir(&dir) {
            Ok(read) => {
                if depth == 0 {
                    readable_roots += 1;
                }
                read
            }
            Err(error) => {
                if depth == 0 && first_root_error.is_none() {
                    first_root_error = Some(format!("Could not search {}: {error}", dir.display()));
                }
                continue;
            }
        };

        let mut entries: Vec<_> = read.filter_map(Result::ok).collect();
        entries.sort_by(|left, right| {
            left.file_name()
                .to_string_lossy()
                .to_lowercase()
                .cmp(&right.file_name().to_string_lossy().to_lowercase())
        });

        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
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
            if !name.to_lowercase().contains(&needle) {
                continue;
            }
            let file_key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !seen_files.insert(file_key) {
                continue;
            }
            if matches.len() >= max_results {
                truncated = true;
                break 'walk;
            }
            let folder = display_folder(&root, &label, &path);
            matches.push(ScriptMatch {
                name,
                path: path.to_string_lossy().into_owned(),
                folder,
            });
        }
    }

    if readable_roots == 0 {
        if let Some(error) = first_root_error {
            return Err(error);
        }
    }

    matches.sort_by(|left, right| {
        let left_prefix = left.name.to_lowercase().starts_with(&needle);
        let right_prefix = right.name.to_lowercase().starts_with(&needle);
        right_prefix
            .cmp(&left_prefix)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.folder.to_lowercase().cmp(&right.folder.to_lowercase()))
            .then_with(|| left.path.to_lowercase().cmp(&right.path.to_lowercase()))
    });

    Ok(FindScriptsResult { matches, truncated })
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
        fs::create_dir_all(library.path().join("reports/q1")).unwrap();
        fs::write(library.path().join("reports/q1/Revenue_Summary.SQL"), "").unwrap();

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

        fs::create_dir_all(pinned.path().join("metrics")).unwrap();
        fs::write(pinned.path().join("metrics/rev_check.rs"), "").unwrap();
        fs::write(pinned.path().join("metrics/rev_notes.txt"), "").unwrap();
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
        let deep = root.path().join("d1/d2/d3");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("deep_script.py"), "").unwrap();
        fs::write(root.path().join("d1/d2/shallow_script.py"), "").unwrap();
        let bounded =
            find_scripts_with_limits(&[root.path().to_path_buf()], "script", 50, 2).unwrap();
        let names: Vec<_> = bounded.matches.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["shallow_script.py"]);

        // Result cap sets truncated = true and returns at most max_results.
        for i in 0..5 {
            fs::write(root.path().join(format!("batch_{i}.py")), "").unwrap();
        }
        let capped = find_scripts_with_limits(&[root.path().to_path_buf()], "batch", 3, 4).unwrap();
        assert_eq!(capped.matches.len(), 3);
        assert!(capped.truncated);
    }

    #[test]
    fn find_scripts_reports_unreadable_roots_and_handles_empty_query() {
        let missing = tempdir().unwrap().path().join("does-not-exist");
        assert!(find_scripts(std::slice::from_ref(&missing), "foo").is_err());

        let empty = find_scripts(&[missing], "   ").unwrap();
        assert!(empty.matches.is_empty());
        assert!(!empty.truncated);
    }
}
