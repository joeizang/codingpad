//! Bundled compiler/kernel assets; only a .NET runtime is needed by installed apps.
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{process::Command, sync::OnceCell};

use crate::{
    dap::DapAdapterLaunch,
    toolchains::{newest_runtime_version, resolve_dotnet},
};

include!(concat!(env!("OUT_DIR"), "/csharp_assets.rs"));

pub(crate) const NOT_FOUND: &str = ".NET was not found.";
const NETCOREDBG_ENV: &str = "CODINGPAD_NETCOREDBG";
const DNCDBG_ENV: &str = "CODINGPAD_DNCDBG";

pub(super) struct Installation {
    executable: PathBuf,
    version: String,
    files: Arc<tempfile::TempDir>,
}

pub(super) struct PreparedLaunch {
    pub executable: PathBuf,
    pub version: String,
    pub kernel_dll: PathBuf,
    pub files: Arc<tempfile::TempDir>,
}

// One successful preparation per supervisor (the desktop's app lifetime).
// Failed or cancelled preparation remains retryable, including missing .NET.
pub(super) async fn prepared_launch(
    cache: &OnceCell<Installation>,
    data_dir: Option<&Path>,
    dotnet: Option<&Path>,
) -> Result<PreparedLaunch, String> {
    let installation = cache
        .get_or_try_init(|| async {
            let executable = match dotnet {
                Some(dotnet) => dotnet.to_path_buf(),
                None => resolve_dotnet(data_dir).await,
            };
            prepare(executable).await
        })
        .await?;
    Ok(PreparedLaunch {
        executable: installation.executable.clone(),
        version: installation.version.clone(),
        kernel_dll: installation.files.path().join("CodingPad.Kernel.dll"),
        files: installation.files.clone(),
    })
}

pub(super) async fn command(
    cache: &OnceCell<Installation>,
    data_dir: Option<&Path>,
    dotnet: Option<&Path>,
) -> Result<(Command, Arc<tempfile::TempDir>), String> {
    let prepared = prepared_launch(cache, data_dir, dotnet).await?;
    let mut command = Command::new(&prepared.executable);
    command
        .args(["exec", "--fx-version", &prepared.version])
        .arg(&prepared.kernel_dll);
    Ok((command, prepared.files))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdapterKind {
    Dncdbg,
    Netcoredbg,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsharpDebugAdapter {
    pub executable: PathBuf,
    pub(crate) kind: AdapterKind,
}

impl CsharpDebugAdapter {
    pub fn is_dncdbg(&self) -> bool {
        self.kind == AdapterKind::Dncdbg
    }
}

fn dncdbg_executable_name() -> &'static str {
    if cfg!(windows) {
        "dncdbg.exe"
    } else {
        "dncdbg"
    }
}

/// Locate the C# adapter: `CODINGPAD_NETCOREDBG`, then `CODINGPAD_DNCDBG`, then
/// the installed app's resources, then `target/tools/dncdbg` for development,
/// then `tools/dncdbg` in the app data directory. The Intel Mac build ships no
/// adapter (D83), so there the not-found error says so instead.
pub fn resolve_csharp_debug_adapter(data_dir: Option<&Path>) -> Result<CsharpDebugAdapter, String> {
    resolve_csharp_debug_adapter_with_resources(data_dir, None)
}

pub(super) fn resolve_csharp_debug_adapter_with_resources(
    data_dir: Option<&Path>,
    resource_dir: Option<&Path>,
) -> Result<CsharpDebugAdapter, String> {
    let netcoredbg = std::env::var_os(NETCOREDBG_ENV);
    let dncdbg = std::env::var_os(DNCDBG_ENV);
    let mut roots = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        roots.push(exe);
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    resolve_csharp_debug_adapter_from(
        netcoredbg.as_deref().map(Path::new),
        dncdbg.as_deref().map(Path::new),
        &roots,
        data_dir,
        resource_dir,
    )
}

fn resolve_csharp_debug_adapter_from(
    netcoredbg: Option<&Path>,
    dncdbg: Option<&Path>,
    search_roots: &[PathBuf],
    data_dir: Option<&Path>,
    resource_dir: Option<&Path>,
) -> Result<CsharpDebugAdapter, String> {
    let exe_name = dncdbg_executable_name();
    for (path, env, kind) in [
        (netcoredbg, NETCOREDBG_ENV, AdapterKind::Netcoredbg),
        (dncdbg, DNCDBG_ENV, AdapterKind::Dncdbg),
    ] {
        if let Some(path) = path.filter(|path| !path.as_os_str().is_empty()) {
            if path.is_file() {
                return Ok(CsharpDebugAdapter {
                    executable: path.to_path_buf(),
                    kind,
                });
            }
            return Err(format!(
                "C# debugger not found at {env} ({}). Set {env} to a valid adapter executable or unset it and run `just fetch-dncdbg`.",
                path.display()
            ));
        }
    }

    let default_adapter = |executable| CsharpDebugAdapter {
        executable,
        kind: AdapterKind::Dncdbg,
    };
    if let Some(resource_dir) = resource_dir {
        let candidate = resource_dir.join("tools").join("dncdbg").join(exe_name);
        if candidate.is_file() {
            return Ok(default_adapter(candidate));
        }
    }

    for root in search_roots {
        for ancestor in root.ancestors() {
            let candidate = ancestor
                .join("target")
                .join("tools")
                .join("dncdbg")
                .join(exe_name);
            if candidate.is_file() {
                return Ok(default_adapter(candidate));
            }
            if ancestor.file_name().is_some_and(|name| name == "target") {
                let sibling = ancestor.join("tools").join("dncdbg").join(exe_name);
                if sibling.is_file() {
                    return Ok(default_adapter(sibling));
                }
            }
        }
    }

    if let Some(data_dir) = data_dir {
        let candidate = data_dir.join("tools").join("dncdbg").join(exe_name);
        if candidate.is_file() {
            return Ok(default_adapter(candidate));
        }
    }

    if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        return Err("C# debugging is not included in the Intel Mac build of CodingPad yet.".into());
    }

    Err(format!(
        "C# debugger not found. Run `just fetch-dncdbg` to install it for development, or set {DNCDBG_ENV} to the {exe_name} executable."
    ))
}

/// Build the generic DAP adapter launch description for starting a fresh C#
/// kernel under the adapter, communicating kernel JSON-RPC over a separate
/// authenticated loopback TCP socket.
pub(super) fn debug_launch(
    adapter: CsharpDebugAdapter,
    prepared: &PreparedLaunch,
    port: u16,
    token_hex: &str,
    cwd: &Path,
) -> DapAdapterLaunch {
    let mut launch_arguments = json!({
        "program": prepared.executable.to_string_lossy(),
        "args": ["exec", "--fx-version", prepared.version, prepared.kernel_dll.to_string_lossy()],
        "cwd": cwd.to_string_lossy(),
        "env": {
            "CODINGPAD_KERNEL_PORT": port.to_string(),
            "CODINGPAD_KERNEL_TOKEN": token_hex,
        },
        "stopAtEntry": false,
        "justMyCode": true,
    });
    if adapter.kind == AdapterKind::Dncdbg {
        launch_arguments["env"]["DNCDBG_MEMBERS_PER_PAGE_LIMIT"] =
            json!(crate::dap::MAX_VARIABLE_PAGE.to_string());
        launch_arguments["env"]["DNCDBG_NORMAL_EVAL_TIMEOUT"] =
            json!(crate::csharp_debug_eval::ABORT_AFTER
                .as_millis()
                .to_string());
        // Scope reads also serve hover. Avoid calling user-defined ToString overrides.
        launch_arguments["expressionEvaluationOptions"] = json!({ "allowToString": false });
    }
    DapAdapterLaunch {
        program: adapter.executable,
        args: vec!["--interpreter=vscode".into()],
        adapter_id: "coreclr".into(),
        launch_arguments,
        continuation_paging: adapter.kind == AdapterKind::Dncdbg,
        evaluate_conditions_on_stop: adapter.kind == AdapterKind::Dncdbg,
        condition_calls: None,
        capture_runtime_type: adapter.kind == AdapterKind::Dncdbg,
        format_variable: Some(format_csharp_variable),
        filter_rows: None,
        // Creating a string takes a func-eval, which a number would not.
        thread_exit_drain: (adapter.kind == AdapterKind::Dncdbg).then_some("\"\""),
        format_script_frame_name: Some(format_csharp_frame_name),
        watch_reply: Some(crate::csharp_debug_eval::watch_reply),
        line_map: None,
        native_code: false,
    }
}

/// dncdbg reports logical collection sizes in the runtime's DebuggerDisplay
/// summary. Expose those to the Variables tree as DAP counts.
fn format_csharp_variable(row: &mut serde_json::Value) {
    let ty = row["type"].as_str().unwrap_or_default();
    if ["List", "Dictionary", "HashSet"].iter().any(|kind| {
        ty.strip_prefix("System.Collections.Generic.")
            .and_then(|ty| ty.strip_prefix(kind))
            .is_some_and(|ty| ty.starts_with('<'))
    }) {
        if let Some(count) = row["value"]
            .as_str()
            .and_then(|value| value.strip_prefix("Count = "))
            .and_then(|count| count.parse::<u32>().ok())
        {
            row["indexedVariables"] = json!(count);
            row["continuationPaging"] = json!(true);
        }
    }
}

/// Clean Roslyn compiler-generated names for C# script frames so top-level
/// statements, local functions, async state machines, and lambdas are readable
/// in the call stack.
pub(crate) fn format_csharp_frame_name(raw: &str) -> String {
    let raw = raw.split_once('(').map_or(raw, |(name, _)| name);

    // Local functions (sync or async): e.g.
    // `Program.<<Main>$>g__Add|0_0()` -> `Add()`
    // `Program.<<<Main>$>g__ComputeAsync|0_1>d.MoveNext()` -> `ComputeAsync()`
    // `Helper.<Outer>g__Inner|1_0()` -> `Helper.Inner()`
    if let Some(local_pos) = raw.find(">g__") {
        let after = &raw[local_pos + 4..];
        let local_end = after.find(['|', '>', '(']).unwrap_or(after.len());
        let local_name = &after[..local_end];
        if !local_name.is_empty() {
            let prefix = raw[..local_pos]
                .split(".<")
                .next()
                .unwrap_or("")
                .trim_end_matches('.');
            if prefix.is_empty() || prefix == "Program" {
                return format!("{local_name}()");
            }
            return format!("{prefix}.{local_name}()");
        }
    }

    // Lambdas / anonymous methods: e.g.
    // `Program.<>c.<<Main>$>b__0_0()` -> `<lambda>`
    // `Helper.<>c.<Outer>b__1_0()` -> `Helper.Outer <lambda>`
    if let Some(lambda_pos) = raw.find(">b__") {
        if raw.contains("<Main>$") {
            return "<lambda>".to_owned();
        }
        let before = &raw[..lambda_pos];
        if let Some(open) = before.rfind('<') {
            let enclosing = &before[open + 1..];
            let prefix = raw[..open]
                .split(".<>")
                .next()
                .unwrap_or("")
                .trim_end_matches('.');
            if !enclosing.is_empty() {
                if prefix.is_empty() || prefix == "Program" {
                    return format!("{enclosing} <lambda>");
                }
                return format!("{prefix}.{enclosing} <lambda>");
            }
        }
        return "<lambda>".to_owned();
    }

    // Top-level statements (sync or async): e.g.
    // `Program.<Main>$()` or `Program.<<Main>$>d__0.MoveNext()`
    if raw.contains("<Main>$") {
        return "<top-level>".to_owned();
    }

    // Async state machine on a script type: `Helper.<ComputeAsync>d__2.MoveNext()` -> `Helper.ComputeAsync()`
    if let Some(before_move_next) = raw.strip_suffix(".MoveNext") {
        if let Some(d_pos) = before_move_next.rfind(">d__") {
            let before = &before_move_next[..d_pos];
            if let Some(open) = before.rfind('<') {
                let method = &before[open + 1..];
                let prefix = before[..open].trim_end_matches('.');
                if !method.is_empty() {
                    if prefix.is_empty() || prefix == "Program" {
                        return format!("{method}()");
                    }
                    return format!("{prefix}.{method}()");
                }
            }
        }
    }

    if raw.starts_with('<') && raw.ends_with('>') {
        // dncdbg already labels anonymous functions.
        return raw.to_owned();
    }
    format!("{raw}()")
}

async fn prepare(executable: PathBuf) -> Result<Installation, String> {
    let mut probe = Command::new(&executable);
    probe.arg("--list-runtimes").kill_on_drop(true);
    #[cfg(windows)]
    probe.creation_flags(0x08000000);
    let output = probe
        .output()
        .await
        .map_err(|error| format!("{NOT_FOUND} Install the .NET SDK and run again. {error}"))?;
    let version = newest_runtime_version(&String::from_utf8_lossy(&output.stdout)).ok_or(
        format!("{NOT_FOUND} No supported .NET runtime was found. Install the .NET 10 SDK or later and run again."),
    )?;
    let files = tempfile::tempdir().map_err(|e| e.to_string())?;
    for (name, data) in ASSETS {
        let path = files.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, data).map_err(|e| e.to_string())?;
    }
    Ok(Installation {
        executable,
        version,
        files: Arc::new(files),
    })
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn concurrent_launches_share_one_preparation_and_keep_assets_alive() {
        let cache = tokio::sync::OnceCell::new();
        let (first, second) = tokio::join!(
            super::command(&cache, None, None),
            super::command(&cache, None, None)
        );
        let (first_command, first_files) = first.unwrap();
        let (second_command, second_files) = second.unwrap();
        assert!(std::sync::Arc::ptr_eq(&first_files, &second_files));
        assert_eq!(
            first_command.as_std().get_program(),
            second_command.as_std().get_program()
        );
        assert_eq!(
            first_command.as_std().get_args().collect::<Vec<_>>(),
            second_command.as_std().get_args().collect::<Vec<_>>()
        );
        let directory = first_files.path().to_path_buf();
        drop(cache);
        assert!(directory.join("CodingPad.Kernel.dll").is_file());
        drop(first_files);
        drop(second_files);
        assert!(!directory.exists());
    }

    #[test]
    fn resolves_adapter_overrides_before_resources_then_dev_then_app_data() {
        use super::{resolve_csharp_debug_adapter_from as resolve, AdapterKind};
        let root = tempfile::tempdir().unwrap();
        let exe_name = super::dncdbg_executable_name();
        let roots = [root.path().join("target/debug/deps")];
        let data = root.path().join("data");
        let resources = root.path().join("resources");
        let resource_exe = resources.join("tools/dncdbg").join(exe_name);
        let app_exe = data.join("tools/dncdbg").join(exe_name);
        let dev_exe = root.path().join("target/tools/dncdbg").join(exe_name);

        let override_exe = root.path().join(exe_name);
        let missing_exe = root.path().join("missing");
        let resolve =
            |netcoredbg, dncdbg| resolve(netcoredbg, dncdbg, &roots, Some(&data), Some(&resources));
        let missing = resolve(None, None).unwrap_err();
        if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            assert!(missing.contains("not included in the Intel Mac build"));
        } else {
            assert!(missing.contains("just fetch-dncdbg"));
        }
        for path in [&app_exe, &dev_exe, &resource_exe] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"").unwrap();
            assert_eq!(resolve(None, None).unwrap().executable, *path);
        }

        std::fs::write(&override_exe, b"").unwrap();
        let adapter = resolve(None, Some(&override_exe)).unwrap();
        assert_eq!(adapter.executable, override_exe);
        assert_eq!(adapter.kind, AdapterKind::Dncdbg);
        let adapter = resolve(Some(&app_exe), Some(&override_exe)).unwrap();
        assert_eq!(adapter.executable, app_exe);
        assert_eq!(adapter.kind, AdapterKind::Netcoredbg);
        assert!(resolve(Some(&missing_exe), Some(&override_exe))
            .unwrap_err()
            .contains("CODINGPAD_NETCOREDBG"));
        assert!(resolve(None, Some(&missing_exe))
            .unwrap_err()
            .contains("CODINGPAD_DNCDBG"));
    }

    #[test]
    fn ignores_empty_adapter_overrides() {
        use super::{resolve_csharp_debug_adapter_from as resolve, AdapterKind};
        use std::path::Path;

        let root = tempfile::tempdir().unwrap();
        let adapter = root
            .path()
            .join("tools/dncdbg")
            .join(super::dncdbg_executable_name());
        std::fs::create_dir_all(adapter.parent().unwrap()).unwrap();
        std::fs::write(&adapter, b"").unwrap();
        let empty = Some(Path::new(""));
        let explicit = resolve(empty, Some(&adapter), &[], None, None).unwrap();
        assert_eq!(explicit.kind, AdapterKind::Dncdbg);
        assert_eq!(explicit.executable, adapter);
        assert_eq!(
            resolve(empty, empty, &[], Some(root.path()), None)
                .unwrap()
                .executable,
            adapter
        );
    }

    #[test]
    fn format_csharp_frame_name_cleans_compiler_generated_script_frames() {
        assert_eq!(
            super::format_csharp_frame_name("Program.<Main>$()"),
            "<top-level>"
        );
        assert_eq!(
            super::format_csharp_frame_name("Program.<<Main>$>d__0.MoveNext()"),
            "<top-level>"
        );
        assert_eq!(
            super::format_csharp_frame_name("Program.<<Main>$>g__Add|0_0()"),
            "Add()"
        );
        assert_eq!(
            super::format_csharp_frame_name("Program.<<<Main>$>g__ComputeAsync|0_1>d.MoveNext()"),
            "ComputeAsync()"
        );
        assert_eq!(
            super::format_csharp_frame_name("Program.<>c.<<Main>$>b__0_0()"),
            "<lambda>"
        );
        assert_eq!(
            super::format_csharp_frame_name("Program.<>c__DisplayClass0_0.<<Main>$>b__0()"),
            "<lambda>"
        );
        assert_eq!(
            super::format_csharp_frame_name("Helper.<ComputeAsync>d__2.MoveNext()"),
            "Helper.ComputeAsync()"
        );
        assert_eq!(
            super::format_csharp_frame_name("Helper.<Outer>g__Inner|1_0()"),
            "Helper.Inner()"
        );
        assert_eq!(
            super::format_csharp_frame_name("Helper.<>c.<Outer>b__1_0()"),
            "Helper.Outer <lambda>"
        );
        assert_eq!(
            super::format_csharp_frame_name("Helper.Add()"),
            "Helper.Add()"
        );
        assert_eq!(
            super::format_csharp_frame_name("Helper.Log__Add()"),
            "Helper.Log__Add()"
        );
        assert_eq!(
            super::format_csharp_frame_name("debug__log()"),
            "debug__log()"
        );
    }
}
