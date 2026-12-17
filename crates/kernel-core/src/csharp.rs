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
pub const NETCOREDBG_ENV: &str = "CODINGPAD_NETCOREDBG";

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

fn netcoredbg_executable_name() -> &'static str {
    if cfg!(windows) {
        "netcoredbg.exe"
    } else {
        "netcoredbg"
    }
}

/// Locate the netcoredbg executable for C# debugging:
/// 1. `CODINGPAD_NETCOREDBG` environment variable (explicit override)
/// 2. Dev location `target/tools/netcoredbg/netcoredbg[.exe]` (populated by `just fetch-netcoredbg`)
/// 3. Optional app data directory `tools/netcoredbg/netcoredbg[.exe]`
pub fn resolve_netcoredbg(data_dir: Option<&Path>) -> Result<PathBuf, String> {
    let override_path = std::env::var_os(NETCOREDBG_ENV).map(PathBuf::from);
    let mut roots = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        roots.push(exe);
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    resolve_netcoredbg_from(override_path.as_deref(), &roots, data_dir)
}

fn resolve_netcoredbg_from(
    env_override: Option<&Path>,
    search_roots: &[PathBuf],
    data_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let exe_name = netcoredbg_executable_name();
    if let Some(path) = env_override.filter(|value| !value.as_os_str().is_empty()) {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        return Err(format!(
            "C# debugger not found at {NETCOREDBG_ENV} ({}). Set {NETCOREDBG_ENV} to a valid {exe_name} executable or unset it and run `just fetch-netcoredbg`.",
            path.display()
        ));
    }

    for root in search_roots {
        for ancestor in root.ancestors() {
            let candidate = ancestor
                .join("target")
                .join("tools")
                .join("netcoredbg")
                .join(exe_name);
            if candidate.is_file() {
                return Ok(candidate);
            }
            if ancestor.file_name().is_some_and(|name| name == "target") {
                let sibling = ancestor.join("tools").join("netcoredbg").join(exe_name);
                if sibling.is_file() {
                    return Ok(sibling);
                }
            }
        }
    }

    if let Some(data_dir) = data_dir {
        let candidate = data_dir.join("tools").join("netcoredbg").join(exe_name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    Err(format!(
        "C# debugger not found. Run `just fetch-netcoredbg` to install netcoredbg for development, or set {NETCOREDBG_ENV} to the {exe_name} executable."
    ))
}

/// Build the generic DAP adapter launch description for starting a fresh C#
/// kernel under netcoredbg, communicating kernel JSON-RPC over a separate
/// authenticated loopback TCP socket.
pub(super) fn debug_launch(
    netcoredbg: PathBuf,
    prepared: &PreparedLaunch,
    port: u16,
    token_hex: &str,
    cwd: &Path,
) -> DapAdapterLaunch {
    DapAdapterLaunch {
        program: netcoredbg,
        args: vec!["--interpreter=vscode".into()],
        adapter_id: "coreclr".into(),
        launch_arguments: json!({
            "program": prepared.executable.to_string_lossy(),
            "args": [
                "exec",
                "--fx-version",
                prepared.version,
                prepared.kernel_dll.to_string_lossy(),
            ],
            "cwd": cwd.to_string_lossy(),
            "env": {
                "CODINGPAD_KERNEL_PORT": port.to_string(),
                "CODINGPAD_KERNEL_TOKEN": token_hex,
            },
            "stopAtEntry": false,
            "justMyCode": true,
        }),
        format_script_frame_name: Some(format_csharp_frame_name),
        watch_reply: Some(crate::csharp_debug_eval::watch_reply),
    }
}

/// Clean Roslyn compiler-generated names for C# script frames so top-level
/// statements, local functions, async state machines, and lambdas are readable
/// in the call stack.
pub(crate) fn format_csharp_frame_name(raw: &str) -> String {
    let params = raw
        .rfind('(')
        .filter(|_| raw.ends_with(')'))
        .map(|start| &raw[start..])
        .unwrap_or("()");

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
            let is_async = raw.ends_with(".MoveNext()");
            let display_params = if is_async { "()" } else { params };
            if prefix.is_empty() || prefix == "Program" {
                return format!("{local_name}{display_params}");
            }
            return format!("{prefix}.{local_name}{display_params}");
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
    if let Some(before_move_next) = raw.strip_suffix(".MoveNext()") {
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

    raw.to_owned()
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
    fn resolve_netcoredbg_prefers_env_then_dev_folder_and_reports_clear_error() {
        let root = tempfile::tempdir().unwrap();
        let exe_name = super::netcoredbg_executable_name();

        let missing =
            super::resolve_netcoredbg_from(None, &[root.path().to_path_buf()], None).unwrap_err();
        assert!(missing.starts_with("C# debugger not found."));

        let bad_env = root.path().join("does-not-exist");
        let missing_env =
            super::resolve_netcoredbg_from(Some(&bad_env), &[root.path().to_path_buf()], None)
                .unwrap_err();
        assert!(missing_env.starts_with("C# debugger not found"));

        let dev_exe = root
            .path()
            .join("target")
            .join("tools")
            .join("netcoredbg")
            .join(exe_name);
        std::fs::create_dir_all(dev_exe.parent().unwrap()).unwrap();
        std::fs::write(&dev_exe, b"").unwrap();
        let nested = root.path().join("target").join("debug").join("deps");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(
            super::resolve_netcoredbg_from(None, &[nested], None).unwrap(),
            dev_exe
        );

        let override_exe = root.path().join(exe_name);
        std::fs::write(&override_exe, b"").unwrap();
        assert_eq!(
            super::resolve_netcoredbg_from(Some(&override_exe), &[root.path().to_path_buf()], None)
                .unwrap(),
            override_exe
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
