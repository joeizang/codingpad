//! The debugpy adapter for Python scripts.
use serde_json::{json, Map, Value};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use crate::{dap::DapAdapterLaunch, python_debug_eval, toolchains, PythonLaunch};

const DEBUGPY_ENV: &str = "CODINGPAD_DEBUGPY";

/// Variables debugpy sets for its own use in the process it debugs.
const DEBUGPY_VARIABLES: [&str; 4] = [
    "DEBUGPY_RUNNING",
    "PYDEVD_USE_FRAME_EVAL",
    "PYTHONIOENCODING",
    "PYTHONUNBUFFERED",
];

/// Locate the `debugpy` package: `CODINGPAD_DEBUGPY`, then the installed app's
/// resources, then `target/tools/debugpy` for development, then `tools/debugpy`
/// in the app data directory.
pub fn resolve_python_debug_adapter(data_dir: Option<&Path>) -> Result<PathBuf, String> {
    resolve_python_debug_adapter_with_resources(data_dir, None)
}

pub(super) fn resolve_python_debug_adapter_with_resources(
    data_dir: Option<&Path>,
    resource_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let debugpy = std::env::var_os(DEBUGPY_ENV);
    resolve_python_debug_adapter_from(
        debugpy.as_deref().map(Path::new),
        &toolchains::bundled_tool_roots(),
        data_dir,
        resource_dir,
    )
}

fn has_adapter(package: &Path) -> bool {
    package.join("adapter").join("__main__.py").is_file()
}

fn resolve_python_debug_adapter_from(
    debugpy: Option<&Path>,
    search_roots: &[PathBuf],
    data_dir: Option<&Path>,
    resource_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(path) = debugpy.filter(|path| !path.as_os_str().is_empty()) {
        // Either the unpacked wheel or the package inside it.
        return [path.join("debugpy"), path.to_path_buf()]
            .into_iter()
            .find(|package| has_adapter(package))
            .ok_or_else(|| {
                format!(
                    "Python debugger not found at {DEBUGPY_ENV} ({}). Set {DEBUGPY_ENV} to a folder that contains the debugpy package or unset it and run `just fetch-debugpy`.",
                    path.display()
                )
            });
    }
    toolchains::find_bundled_tool(
        &Path::new("debugpy").join("debugpy"),
        search_roots,
        data_dir,
        resource_dir,
        has_adapter,
    )
    .ok_or_else(|| {
        format!(
            "Python debugger not found. Run `just fetch-debugpy` to install it for development, or set {DEBUGPY_ENV} to a folder that contains the debugpy package."
        )
    })
}

/// What `DEBUGPY_VARIABLES` hold in the app's own environment, as a JSON object
/// of each name and its value, or null where it isn't set. The kernel puts them
/// back, so that a script sees the same environment as in a normal run.
fn original_environment(variable: impl Fn(&str) -> Option<OsString>) -> String {
    let variables: Map<String, Value> = DEBUGPY_VARIABLES
        .iter()
        .map(|name| {
            let value = variable(name).map(|value| value.to_string_lossy().into_owned());
            ((*name).to_owned(), json!(value))
        })
        .collect();
    Value::Object(variables).to_string()
}

/// Build the DAP launch description for starting a fresh Python kernel under
/// debugpy. Both use the script's own interpreter, so packages match a run's.
pub(super) fn debug_launch(
    debugpy: &Path,
    python: &PythonLaunch,
    source_path: &str,
    port: u16,
    token_hex: &str,
    cwd: &Path,
) -> DapAdapterLaunch {
    let launch_arguments = json!({
        "python": [python.executable.to_string_lossy()],
        "pythonArgs": PythonLaunch::ARGS,
        "program": python.kernel.to_string_lossy(),
        "cwd": cwd.to_string_lossy(),
        "env": {
            "CODINGPAD_KERNEL_PORT": port.to_string(),
            "CODINGPAD_KERNEL_TOKEN": token_hex,
            "CODINGPAD_KERNEL_ENV": original_environment(|name| std::env::var_os(name)),
            // Null unsets it. debugpy never connects to the adapter if this was
            // inherited, as when the app itself was started under debugpy.
            "DEBUGPY_RUNNING": null,
        },
        "console": "internalConsole",
        // Child processes would each wait for a debug session of their own.
        "subProcess": false,
        // Just My Code means the script alone (D79). By itself, justMyCode also
        // counts the kernel, the dump helpers and any module outside
        // site-packages.
        "justMyCode": true,
        "rules": [
            { "path": escape_glob(source_path), "include": true },
            { "path": "**", "include": false },
        ],
    });
    DapAdapterLaunch {
        program: python.executable.clone(),
        args: vec![
            "-I".into(),
            debugpy.join("adapter").to_string_lossy().into_owned(),
        ],
        adapter_id: "debugpy".into(),
        launch_arguments,
        continuation_paging: false,
        evaluate_conditions_on_stop: false,
        line_condition: Some(python_debug_eval::line_condition),
        condition_calls: None,
        capture_runtime_type: false,
        format_variable: None,
        filter_rows: None,
        thread_exit_drain: None,
        format_script_frame_name: None,
        watch_reply: Some(python_debug_eval::watch_reply),
        line_map: None,
        native_code: false,
    }
}

/// Match a path literally in a debugpy rule, which reads it as a glob.
fn escape_glob(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len());
    for character in path.chars() {
        if matches!(character, '*' | '?' | '[') {
            escaped.extend(['[', character, ']']);
        } else {
            escaped.push(character);
        }
    }
    escaped
}

/// Whether the file at `path` holds `source`, ignoring line-ending style.
///
/// debugpy checks breakpoints against the file on disk: it moves one on a line
/// that has no code there, and drops one in a file that doesn't exist. A script
/// with unsaved edits is therefore debugged from a copy.
pub(super) fn is_saved(path: &Path, source: &str) -> bool {
    std::fs::read_to_string(path)
        .is_ok_and(|saved| saved.replace("\r\n", "\n") == source.replace("\r\n", "\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn install(package: &Path) {
        std::fs::create_dir_all(package.join("adapter")).unwrap();
        std::fs::write(package.join("adapter/__main__.py"), b"").unwrap();
    }

    #[test]
    fn resolves_the_override_before_resources_then_dev_then_app_data() {
        let root = tempfile::tempdir().unwrap();
        let roots = [root.path().join("target/debug/deps")];
        let data = root.path().join("data");
        let resources = root.path().join("resources");
        let resolve = |debugpy| {
            resolve_python_debug_adapter_from(debugpy, &roots, Some(&data), Some(&resources))
        };

        assert!(resolve(None).unwrap_err().contains("just fetch-debugpy"));
        for tools in [
            data.join("tools"),
            root.path().join("target/tools"),
            resources.join("tools"),
        ] {
            let package = tools.join("debugpy").join("debugpy");
            install(&package);
            assert_eq!(resolve(None).unwrap(), package);
            assert_eq!(resolve(Some(Path::new(""))).unwrap(), package);
        }

        let wheel = root.path().join("wheel");
        let package = wheel.join("debugpy");
        assert!(resolve(Some(&wheel)).unwrap_err().contains(DEBUGPY_ENV));
        install(&package);
        assert_eq!(resolve(Some(&wheel)).unwrap(), package);
        assert_eq!(resolve(Some(&package)).unwrap(), package);
    }

    #[test]
    fn the_kernel_is_told_which_of_debugpys_variables_were_already_set() {
        let environment = original_environment(|name| match name {
            "PYTHONUNBUFFERED" => Some("yes".into()),
            "PYTHONIOENCODING" => Some("".into()),
            _ => None,
        });
        assert_eq!(
            serde_json::from_str::<Value>(&environment).unwrap(),
            json!({
                "DEBUGPY_RUNNING": null,
                "PYDEVD_USE_FRAME_EVAL": null,
                "PYTHONIOENCODING": "",
                "PYTHONUNBUFFERED": "yes",
            })
        );
    }

    #[test]
    fn script_paths_are_matched_literally_in_rules() {
        assert_eq!(escape_glob("/home/a b/x.py"), "/home/a b/x.py");
        assert_eq!(escape_glob("/a[1]/b*/c?.py"), "/a[[]1]/b[*]/c[?].py");
    }

    #[test]
    fn a_script_is_saved_only_while_the_file_matches() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("script.py");
        assert!(!is_saved(&path, "x = 1\n"));
        std::fs::write(&path, "x = 1\r\ny = 2\r\n").unwrap();
        assert!(is_saved(&path, "x = 1\ny = 2\n"));
        assert!(!is_saved(&path, "\nx = 1\ny = 2\n"));
    }
}
