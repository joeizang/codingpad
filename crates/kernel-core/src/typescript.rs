use crate::{
    dap::DapAdapterLaunch,
    databases::DatabaseKind,
    shadow::{ShadowProject, ShadowProjects},
    typescript_debug_eval,
};
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, CallExpression, Expression, ImportExpression, Statement, TSExternalModuleReference,
    TSImportType, TemplateLiteral,
};
use oxc_ast_visit::{walk, Visit};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs, io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    process::{Child, ChildStdin, Command},
    time::timeout,
};

/// The kernel and what it imports, by file name.
const KERNEL_FILES: [(&str, &str); 9] = [
    (
        "kernel.ts",
        include_str!("../../../kernels/typescript/kernel.ts"),
    ),
    ("run.ts", include_str!("../../../kernels/typescript/run.ts")),
    (
        "dump.ts",
        include_str!("../../../kernels/typescript/dump.ts"),
    ),
    (
        "dumpString.ts",
        include_str!("../../../kernels/typescript/dumpString.ts"),
    ),
    (
        "database.ts",
        include_str!("../../../kernels/typescript/database.ts"),
    ),
    (
        "errors.ts",
        include_str!("../../../kernels/typescript/errors.ts"),
    ),
    (
        "message.ts",
        include_str!("../../../kernels/typescript/message.ts"),
    ),
    (
        "debugSource.ts",
        include_str!("../../../kernels/typescript/debugSource.ts"),
    ),
    ("runtime.ts", RUNTIME),
];
/// What only Debug needs besides.
const DEBUG_FILES: [(&str, &str); 6] = [
    (
        "debugKernel.ts",
        include_str!("../../../kernels/typescript/debugKernel.ts"),
    ),
    (
        "debugBridge.ts",
        include_str!("../../../kernels/typescript/debugBridge.ts"),
    ),
    (
        "debugBanner.ts",
        include_str!("../../../kernels/typescript/debugBanner.ts"),
    ),
    (
        "debugSyntax.ts",
        include_str!("../../../kernels/typescript/debugSyntax.ts"),
    ),
    (
        "debugValues.ts",
        include_str!("../../../kernels/typescript/debugValues.ts"),
    ),
    (
        "debugHelper.ts",
        include_str!("../../../kernels/typescript/debugHelper.ts"),
    ),
];
const RUNTIME: &str = include_str!("../../../runtimes/typescript/codingpad/index.ts");
const CODINGPAD_TYPES: &str = include_str!("../../../runtimes/typescript/codingpad/index.d.ts");
const FALLBACK_GLOBALS: &str = include_str!("../../../runtimes/typescript/codingpad/globals.d.ts");

/// Pinned with the Bun version CI installs and the private installer uses.
const BUN_TYPES_VERSION: &str = crate::toolchains::BUN_VERSION;

pub(crate) fn command(bun: &Path, project: &Project) -> Result<(Command, Arc<TempDir>), String> {
    let files = tempfile::tempdir().map_err(|error| error.to_string())?;
    let scratch = write_kernel(files.path(), &KERNEL_FILES)?;
    let mut command = Command::new(bun);
    command
        .current_dir(scratch)
        .arg("--no-env-file")
        .arg(files.path().join("kernel.ts"));
    if let Some(paths) = project.package_paths()? {
        command.env("NODE_PATH", paths);
    }
    Ok((command, Arc::new(files)))
}

/// Write the kernel to `directory`, and return the empty folder to run it in.
fn write_kernel(directory: &Path, files: &[(&str, &str)]) -> Result<PathBuf, String> {
    for (name, contents) in files {
        fs::write(directory.join(name), contents).map_err(|error| error.to_string())?;
    }
    let scratch = directory.join("scratch");
    fs::create_dir(&scratch).map_err(|error| error.to_string())?;
    Ok(scratch)
}

/// The debug bridge and the kernel it will start.
pub(crate) struct DebugLaunch {
    pub(crate) files: Arc<TempDir>,
    pub(crate) run: PreparedRun,
    bun: PathBuf,
    scratch: PathBuf,
    /// Where the bridge listens for the kernel's inspector.
    socket: Option<PathBuf>,
    lines: usize,
    package_paths: Option<OsString>,
}

impl DebugLaunch {
    pub(crate) fn prepare(bun: PathBuf, run: PreparedRun, source: &str) -> Result<Self, String> {
        // The bridge would only report that it couldn't be started.
        if !bun.is_file() {
            return Err(BUN_NOT_FOUND.into());
        }
        let files = debug_directory().map_err(|error| error.to_string())?;
        let scratch = write_kernel(files.path(), &[&KERNEL_FILES[..], &DEBUG_FILES].concat())?;
        Ok(Self {
            socket: inspector_socket(files.path()).map_err(|error| {
                format!("Could not create a folder for Bun's inspector: {error}")
            })?,
            lines: line_count(source),
            package_paths: run.project.package_paths()?,
            files: Arc::new(files),
            run,
            bun,
            scratch,
        })
    }

    /// Where an unsaved script is taken to be, as in a run.
    pub(crate) fn unsaved_path(&self) -> Result<PathBuf, String> {
        crate::canonical_script_path(&self.scratch.join("scratch.ts"))
    }

    pub(crate) fn adapter(
        &self,
        source_path: &str,
        port: u16,
        token_hex: &str,
    ) -> DapAdapterLaunch {
        let mut environment = serde_json::Map::new();
        if let Some(paths) = &self.package_paths {
            environment.insert("NODE_PATH".into(), json!(paths.to_string_lossy()));
        }
        DapAdapterLaunch {
            program: self.bun.clone(),
            args: vec![
                "--no-env-file".into(),
                // Not the app's folder, where a bunfig.toml could change the bridge.
                format!("--cwd={}", self.scratch.display()),
                self.files
                    .path()
                    .join("debugBridge.ts")
                    .to_string_lossy()
                    .into_owned(),
            ],
            adapter_id: "bun".into(),
            // Sent over stdin, so that no secret is on a command line.
            launch_arguments: json!({
                "kernel": self.files.path().join("debugKernel.ts"),
                "script": source_path,
                "lines": self.lines,
                "cwd": self.scratch,
                "env": environment,
                "hello": { "port": port, "token": token_hex },
                "socket": self.socket,
            }),
            format_script_frame_name: None,
            continuation_paging: false,
            evaluate_conditions_on_stop: false,
            line_condition: Some(typescript_debug_eval::line_condition),
            condition_calls: None,
            capture_runtime_type: false,
            format_variable: None,
            filter_rows: None,
            thread_exit_drain: None,
            watch_reply: Some(typescript_debug_eval::watch_reply),
            line_map: None,
            native_code: false,
        }
    }
}

/// A Unix socket's path is limited to about 100 bytes, which a long `TMPDIR` can
/// use up by itself.
fn debug_directory() -> io::Result<TempDir> {
    const MAX_DIRECTORY: usize = 60;
    if cfg!(unix) && env::temp_dir().as_os_str().len() > MAX_DIRECTORY {
        return tempfile::tempdir_in("/tmp");
    }
    tempfile::tempdir()
}

/// Whoever can reach Bun's inspector can run code as the user, and D65 doesn't
/// trust the machine's other users. They can read a command line, so on Unix the
/// inspector uses a socket in a folder that only this user can open.
#[cfg(unix)]
fn inspector_socket(directory: &Path) -> io::Result<Option<PathBuf>> {
    use std::os::unix::fs::DirBuilderExt;
    let folder = directory.join("inspector");
    fs::DirBuilder::new().mode(0o700).create(&folder)?;
    Ok(Some(folder.join("bun.sock")))
}

/// On Windows it uses a WebSocket on loopback, with a random path.
#[cfg(not(unix))]
fn inspector_socket(_: &Path) -> io::Result<Option<PathBuf>> {
    Ok(None)
}

/// How many lines the editor shows for a script.
fn line_count(source: &str) -> usize {
    source.replace("\r\n", "\n").split(['\n', '\r']).count()
}

pub(crate) struct Project {
    pub(crate) shadow: ShadowProject,
    pub(crate) imports: Imports,
}

pub(crate) struct PreparedRun {
    pub(crate) project: Arc<Project>,
    pub(crate) sql_server_driver: Option<PathBuf>,
    pub(crate) final_expression: Option<FinalExpression>,
}

pub(crate) async fn prepare_run(
    projects: &ShadowProjects,
    script_id: &str,
    source: &str,
    script: Option<Script>,
    connection: Option<DatabaseKind>,
    mut notice: impl FnMut(String),
) -> Result<PreparedRun, String> {
    let (imports, final_expression) = script.map_or((None, None), |script| {
        (Some(script.imports), script.final_expression)
    });
    let sql_server_driver = if connection == Some(DatabaseKind::SqlServer) {
        Some(projects.typescript_sql_server_driver(&mut notice).await?)
    } else {
        None
    };
    let project = projects
        .prepare_typescript(script_id, source, imports, false, notice)
        .await?;
    Ok(PreparedRun {
        project,
        sql_server_driver,
        final_expression,
    })
}

impl Project {
    /// `NODE_PATH` for a kernel that uses this project's packages. Bun's resolver
    /// finds them there even when the script lives outside the shadow project.
    fn package_paths(&self) -> Result<Option<OsString>, String> {
        if self.imports.0.is_empty() {
            return Ok(None);
        }
        let inherited = env::var_os("NODE_PATH").unwrap_or_default();
        let paths = std::iter::once(self.shadow.root().join("node_modules"))
            .chain(env::split_paths(&inherited).filter(|path| !path.as_os_str().is_empty()));
        env::join_paths(paths)
            .map(Some)
            .map_err(|error| format!("Could not set the TypeScript package search path: {error}"))
    }

    pub(crate) async fn prepare(
        bun: &Path,
        imports: Imports,
        types: bool,
        mut notice: impl FnMut(String),
        #[cfg(test)] registry: Option<&str>,
    ) -> Result<Self, String> {
        let shadow = ShadowProject::temporary("script.ts")?;
        let root = shadow.root();
        // Install under the original module name, including its version.
        // TypeScript then resolves package exports and declarations normally.
        let manifest = json!({
            "name": "codingpad-script",
            "private": true,
            "type": "module",
            "dependencies": imports.0,
        });
        fs::write(root.join("package.json"), manifest.to_string()).map_err(|error| {
            format!("Could not write package.json for the TypeScript shadow project: {error}")
        })?;
        fs::write(root.join("codingpad.d.ts"), CODINGPAD_TYPES).map_err(|error| {
            format!("Could not write codingpad.d.ts for the TypeScript shadow project: {error}")
        })?;
        fs::write(root.join("globals.d.ts"), FALLBACK_GLOBALS).map_err(|error| {
            format!("Could not write globals.d.ts for the TypeScript shadow project: {error}")
        })?;
        if !imports.0.is_empty() {
            let packages = imports.0.keys().cloned().collect::<Vec<_>>().join(", ");
            notice(format!("Installing TypeScript packages: {packages}"));
            let mut command = Command::new(bun);
            command
                .current_dir(root)
                .args([
                    "--no-env-file",
                    "install",
                    "--prefer-offline",
                    "--ignore-scripts",
                    "--no-progress",
                ])
                .env("NO_COLOR", "1")
                .stdin(Stdio::null())
                .kill_on_drop(true);
            #[cfg(test)]
            if let Some(registry) = registry {
                command
                    .arg("--registry")
                    .arg(registry)
                    .arg("--cache-dir")
                    .arg(root.join("test-cache"));
            }
            #[cfg(unix)]
            command.process_group(0);
            #[cfg(windows)]
            command.creation_flags(0x08000000 | 0x00000200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
            let output = command.output().await.map_err(|error| {
                bun_not_found(&error).unwrap_or_else(|| {
                    format!("Could not start Bun to install TypeScript packages: {error}")
                })
            })?;
            if !output.status.success() {
                let details = String::from_utf8_lossy(&output.stderr);
                return Err(format!(
                    "Could not install TypeScript packages ({packages}). Check the package versions and registry connection. Bun exited with {}.\n{}",
                    output.status,
                    details.trim()
                ));
            }
        }
        // Prefer real Bun/Node types when the editor asks for them. Run does
        // not need types and must not pay a package install before the kernel
        // starts. The checked-in globals keep common built-ins available when
        // the editor reuses a project that Run prepared, or when installation
        // fails.
        #[cfg(test)]
        let bun_types = types && registry.is_none() && install_bun_types(bun, root).await;
        #[cfg(not(test))]
        let bun_types = types && install_bun_types(bun, root).await;
        let mut files = vec!["script.ts", "codingpad.d.ts"];
        if !bun_types {
            files.push("globals.d.ts");
        }
        let tsconfig = json!({
            "compilerOptions": {
                "module": "ESNext",
                "moduleResolution": "Bundler",
                "target": "ESNext",
                "noEmit": true,
                "strict": true,
                "skipLibCheck": true,
                "lib": ["ESNext", "DOM", "DOM.Iterable"],
                "types": if bun_types { json!(["bun"]) } else { json!([]) },
                // TypeScript 7 removed baseUrl; paths resolve beside tsconfig.
                "paths": { "codingpad": ["./codingpad.d.ts"] },
            },
            "files": files,
        });
        fs::write(root.join("tsconfig.json"), tsconfig.to_string()).map_err(|error| {
            format!("Could not write tsconfig.json for the TypeScript shadow project: {error}")
        })?;
        Ok(Self { shadow, imports })
    }

    pub(crate) fn stage(&self, source: &str) -> Result<(), String> {
        self.shadow.write_source(source)
    }
}

async fn install_bun_types(bun: &Path, root: &Path) -> bool {
    let mut command = Command::new(bun);
    command
        .current_dir(root)
        .args([
            "--no-env-file",
            "add",
            "--dev",
            "--prefer-offline",
            "--ignore-scripts",
            "--no-progress",
        ])
        .arg(format!("@types/bun@{BUN_TYPES_VERSION}"))
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x08000000 | 0x00000200); // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
    let installed = timeout(Duration::from_secs(20), command.status())
        .await
        .ok()
        .and_then(Result::ok)
        .is_some_and(|status| status.success());
    installed && root.join("node_modules/@types/bun/package.json").is_file()
}

/// The actionable message for a missing Bun. The desktop keys the one-click
/// install button off this prefix.
pub(crate) const BUN_NOT_FOUND: &str = "Bun was not found. Choose Install Bun and run to install a private copy for CodingPad, or install Bun from https://bun.com/docs/installation and run the script again.";

pub(crate) fn bun_not_found(error: &io::Error) -> Option<String> {
    (error.kind() == io::ErrorKind::NotFound).then(|| BUN_NOT_FOUND.into())
}

const KERNEL_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) async fn connect(
    child: &mut Child,
    stdin: &mut ChildStdin,
) -> Result<TcpStream, String> {
    // Standard output belongs to the worker's native file descriptors as well
    // as the kernel. Use an authenticated loopback connection for replies.
    let connect = async {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let mut token = [0u8; 32];
        getrandom::fill(&mut token).map_err(std::io::Error::other)?;
        let hello = serde_json::json!({"port": listener.local_addr()?.port(), "token": token});
        stdin.write_all(format!("{hello}\n").as_bytes()).await?;
        stdin.flush().await?;

        tokio::select! {
            stream = crate::accept_kernel(&listener, &token) => stream,
            status = child.wait() => Err(std::io::Error::other(format!(
                "Bun exited during startup ({})", status?
            ))),
        }
    };

    // Bun exiting is caught above, so this limit only bounds a hung startup.
    // A cold start on a loaded Windows machine, with antivirus scanning the new
    // kernel files, can take well over 5 s.
    timeout(KERNEL_STARTUP_TIMEOUT, connect)
        .await
        .map_err(|_| "Timed out connecting to the Bun kernel.".to_owned())?
        .map_err(|error| format!("Could not connect to the Bun kernel: {error}"))
}

pub(crate) fn find_bun() -> PathBuf {
    let name = if cfg!(windows) { "bun.exe" } else { "bun" };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let install = std::env::var_os("BUN_INSTALL").filter(|path| !path.is_empty());
    std::env::split_paths(&path)
        .chain(install.map(|path| PathBuf::from(path).join("bin")))
        .chain(dirs::home_dir().map(|home| home.join(".bun/bin")))
        .find_map(|directory| bun_in_directory(&directory, name, cfg!(windows)))
        .and_then(|path| std::path::absolute(path).ok())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn bun_in_directory(directory: &Path, name: &str, windows: bool) -> Option<PathBuf> {
    let executable = directory.join(name);
    if executable.is_file() {
        return Some(executable);
    }

    // npm creates bun.cmd on Windows. Start the executable it points to
    // directly so the supervisor owns the Bun process, including on Close.
    if windows && directory.join("bun.cmd").is_file() {
        let packages = if directory.ends_with(".bin") {
            directory.parent()?.to_owned()
        } else {
            directory.join("node_modules")
        };
        let executable = packages.join("bun/bin/bun.exe");
        return executable.is_file().then_some(executable);
    }
    None
}

#[derive(Serialize)]
pub(crate) struct FinalExpression {
    start: usize,
    end: usize,
    append: bool,
}

pub(crate) struct Script {
    pub(crate) uses_require: bool,
    pub(crate) imports: Imports,
    pub(crate) final_expression: Option<FinalExpression>,
}

// Reuse the syntax tree for package discovery and the final-expression range.
// Bun still compiles the editor snapshot and reports its syntax errors.
pub(crate) fn parse(source: &str) -> Result<Option<Script>, String> {
    // Oxc refuses a shebang after a byte order mark.
    let text = source.strip_prefix('\u{feff}').unwrap_or(source);
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, text, SourceType::ts()).parse();
    if !parsed.errors.is_empty() {
        return Ok(None);
    }
    let mut imports = Imports::default();
    let mut specifiers = Specifiers::default();
    specifiers.modules.extend(
        parsed
            .module_record
            .requested_modules
            .keys()
            .map(|name| name.as_str()),
    );
    specifiers.visit_program(&parsed.program);
    for specifier in specifiers.modules {
        if let Some((alias, target)) = versioned_package(specifier)? {
            imports.0.insert(alias.to_owned(), target);
        }
    }
    Ok(Some(Script {
        uses_require: specifiers.uses_require,
        imports,
        final_expression: final_expression(text, &parsed.program).map(|expression| {
            // The kernel counts the byte order mark.
            let mark = usize::from(text.len() < source.len());
            FinalExpression {
                start: expression.start + mark,
                end: expression.end + mark,
                ..expression
            }
        }),
    }))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Imports(BTreeMap<String, String>);

impl Imports {
    pub(crate) fn sql_server_driver() -> Self {
        Self(BTreeMap::from([("mssql".to_owned(), "12.7.16".to_owned())]))
    }
}

#[derive(Default)]
struct Specifiers<'a> {
    modules: Vec<&'a str>,
    uses_require: bool,
}

impl<'a> Visit<'a> for Specifiers<'a> {
    fn visit_import_expression(&mut self, import: &ImportExpression<'a>) {
        match &import.source {
            Expression::StringLiteral(source) => self.modules.push(source.value.as_str()),
            Expression::TemplateLiteral(template) => self.template(template),
            _ => (),
        }
        walk::walk_import_expression(self, import);
    }

    fn visit_ts_import_type(&mut self, import: &TSImportType<'a>) {
        self.modules.push(import.source.value.as_str());
        walk::walk_ts_import_type(self, import);
    }

    fn visit_ts_external_module_reference(&mut self, import: &TSExternalModuleReference<'a>) {
        self.modules.push(import.expression.value.as_str());
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if matches!(&call.callee, Expression::Identifier(name) if name.name == "require") {
            self.uses_require = true;
            match call.arguments.as_slice() {
                [Argument::StringLiteral(source)] => self.modules.push(source.value.as_str()),
                [Argument::TemplateLiteral(template)] => self.template(template),
                _ => (),
            }
        }
        walk::walk_call_expression(self, call);
    }
}

impl<'a> Specifiers<'a> {
    fn template(&mut self, template: &TemplateLiteral<'a>) {
        if let [quasi] = template.quasis.as_slice() {
            self.modules
                .extend(quasi.value.cooked.as_ref().map(|text| text.as_str()));
        }
    }
}

fn versioned_package(specifier: &str) -> Result<Option<(&str, String)>, String> {
    // An initial @ belongs to the scope. A later @ before the package
    // subpath separates the npm name from its version.
    let start = if specifier.starts_with('@') {
        let Some((scope, _)) = specifier.split_once('/') else {
            return Ok(None);
        };
        scope.len() + 1
    } else {
        0
    };
    let package = specifier[start..].split('/').next().unwrap_or_default();
    let Some((name, version)) = package.split_once('@') else {
        return Ok(None);
    };
    let alias = &specifier[..start + package.len()];
    let npm_name = &specifier[..start + name.len()];
    let valid_name = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '-'])
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    };
    if !valid_name(name) || (start != 0 && !valid_name(&specifier[1..start - 1])) {
        return Ok(None);
    }
    if version.is_empty()
        || version.ends_with('.')
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-+^~".contains(&byte))
    {
        return Err(format!(
            "Invalid TypeScript package import \"{specifier}\". Use a portable npm version such as 3, 3.x, ^3.20.0, ~3.20.0 or next."
        ));
    }
    Ok(Some((alias, format!("npm:{npm_name}@{version}"))))
}

fn final_expression(source: &str, program: &oxc_ast::ast::Program<'_>) -> Option<FinalExpression> {
    let (span, append) = match program.body.last() {
        Some(Statement::ExpressionStatement(statement)) => (statement.expression.span(), false),
        None => (program.directives.last()?.expression.span(), true),
        _ => return None,
    };
    // Oxc reports UTF-8 byte offsets. Bun slices JavaScript strings in UTF-16.
    let start = source[..span.start as usize].encode_utf16().count();
    let length = span.source_text(source).encode_utf16().count();
    Some(FinalExpression {
        start,
        end: start + length,
        append,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lsp::LanguageServers, DebugEvent, Language, Supervisor};
    use tokio::io::{AsyncBufReadExt, BufReader};

    async fn fixture_registry() -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let registry = format!("http://{}", listener.local_addr().unwrap());
        let manifest = json!({
            "name": "codingpad-fixture",
            "version": "1.2.3",
            "exports": {
                ".": {"types": "./index.d.ts", "default": "./index.cjs"},
            },
        });
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::default(),
        ));
        for (path, contents) in [
            ("package/package.json", manifest.to_string()),
            ("package/index.cjs", "exports.answer = 42;".into()),
            (
                "package/index.d.ts",
                "export declare const answer: number;".into(),
            ),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_size(contents.len() as u64);
            header.set_cksum();
            tar.append_data(&mut header, path, contents.as_bytes())
                .unwrap();
        }
        let archive = tar.into_inner().unwrap().finish().unwrap();
        let mut version = manifest;
        version["dist"] = json!({"tarball": format!("{registry}/fixture.tgz")});
        let metadata = json!({
            "name": "codingpad-fixture",
            "dist-tags": {"latest": "1.2.3"},
            "versions": {"1.2.3": version},
        })
        .to_string();
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(stream);
                let mut request = String::new();
                reader.read_line(&mut request).await.unwrap();
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).await.unwrap() == 0 || header == "\r\n" {
                        break;
                    }
                }
                let (status, mime, body) = match request.split_whitespace().nth(1) {
                    Some("/codingpad-fixture") => {
                        ("200 OK", "application/json", metadata.as_bytes())
                    }
                    Some("/fixture.tgz") => {
                        ("200 OK", "application/octet-stream", archive.as_slice())
                    }
                    _ => ("404 Not Found", "text/plain", &b"Unknown package"[..]),
                };
                let stream = reader.get_mut();
                let headers = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                if stream.write_all(headers.as_bytes()).await.is_ok() {
                    let _ = stream.write_all(body).await;
                }
            }
        });
        (registry, server)
    }

    #[tokio::test]
    async fn shares_versioned_packages_between_the_editor_and_kernel_without_a_live_registry() {
        let (registry, server) = fixture_registry().await;
        let mut supervisor = Supervisor::default();
        Arc::get_mut(&mut supervisor.shadow_projects)
            .unwrap()
            .registry = Some(registry);
        let editor = LanguageServers::default().with_shadow_projects(supervisor.shadow_projects());
        editor.begin_session("editor").await;
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("packages.ts");
        let source = r#"
const { answer } = require("codingpad-fixture@1");
const { answer: imported } = await import(`codingpad-fixture@1`);
answer + imported
"#;
        fs::write(&script, "throw new Error('saved copy ran')").unwrap();

        let missing = "import 'codingpad-fixture@999';";
        let mut notices = Vec::new();
        let error = timeout(
            Duration::from_secs(20),
            supervisor.run_language_at(
                "packages",
                missing,
                Language::Typescript,
                script.to_str(),
                |event| notices.push(event.params["text"].clone()),
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        if error.starts_with("Bun was not found.") && env::var_os("CI").is_none() {
            server.abort();
            return;
        }
        assert!(
            error.contains("Could not install TypeScript packages (codingpad-fixture@999)"),
            "{error}"
        );
        assert_eq!(
            notices,
            ["Installing TypeScript packages: codingpad-fixture@999\n"]
        );

        let prepared = timeout(
            Duration::from_secs(20),
            editor.prepare_typescript("packages", source, "editor"),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        let document = url::Url::parse(&prepared.uri)
            .unwrap()
            .to_file_path()
            .unwrap();
        assert_eq!(fs::read_to_string(&document).unwrap(), source);
        assert!(document
            .with_file_name("node_modules")
            .join("codingpad-fixture@1/index.d.ts")
            .is_file());
        server.abort();
        let _ = server.await;

        for expected in [84, 84, 85] {
            let source = if expected == 85 {
                format!("{source} + 1")
            } else {
                source.to_owned()
            };
            let mut events = Vec::new();
            // Leave room for the kernel's own startup limit on slow runners.
            let result = timeout(
                KERNEL_STARTUP_TIMEOUT + Duration::from_secs(15),
                supervisor.run_language_at(
                    "packages",
                    &source,
                    Language::Typescript,
                    script.to_str(),
                    |event| events.push(event),
                ),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(result.ok, "{events:?}");
            assert_eq!(events[0].params["node"]["v"], expected, "{events:?}");
            assert_eq!(fs::read_to_string(&document).unwrap(), source);
            supervisor.reset("packages").await.unwrap();
        }

        // Debug finds the same packages in a kernel of its own.
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let debug = supervisor.debug_language_at_with_data(
            "packages",
            source,
            Language::Typescript,
            script.to_str(),
            &[4],
            None,
            move |event| events.send(event).unwrap(),
        );
        let answer = async {
            let mut paused_at = None;
            while let Some(event) = received.recv().await {
                match event {
                    DebugEvent::Paused { line, .. } => {
                        paused_at = line;
                        supervisor.debug_continue("packages", None).await.unwrap();
                    }
                    DebugEvent::Kernel { event } if event.method == "dump" => {
                        return (paused_at, event.params["node"]["v"].clone());
                    }
                    _ => {}
                }
            }
            panic!("The debug run dumped nothing");
        };
        let (result, answer) = timeout(Duration::from_secs(20), async {
            tokio::join!(debug, answer)
        })
        .await
        .unwrap();
        assert!(result.unwrap().ok);
        assert_eq!(answer, (Some(4), json!(84)));
        supervisor.close("packages").await;
        assert!(!document.exists());
        assert_eq!(
            fs::read_to_string(script).unwrap(),
            "throw new Error('saved copy ran')"
        );
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn debug_secrets_are_only_in_what_the_bridge_reads() {
        let directory = tempfile::tempdir().unwrap();
        let bun = directory.path().join("bun");
        fs::write(&bun, "").unwrap();
        let projects = ShadowProjects::default();
        let source = "let a = 1;\n";
        let run = prepare_run(&projects, "debug", source, None, None, |_| {})
            .await
            .unwrap();
        let launch = DebugLaunch::prepare(bun.clone(), run, source).unwrap();
        let files = launch.files.path();
        for (name, _) in KERNEL_FILES.iter().chain(&DEBUG_FILES) {
            assert!(files.join(name).is_file(), "{name}");
        }

        let adapter = launch.adapter("/a+b/script.ts", 1234, "abcd");
        assert_eq!(adapter.program, bun);
        assert_eq!(
            adapter.args,
            [
                "--no-env-file".to_owned(),
                format!("--cwd={}", files.join("scratch").display()),
                files.join("debugBridge.ts").to_string_lossy().into_owned(),
            ]
        );
        let arguments = adapter.launch_arguments;
        assert_eq!(arguments["script"], "/a+b/script.ts");
        assert_eq!(arguments["lines"], 2);
        assert_eq!(arguments["hello"], json!({"port": 1234, "token": "abcd"}));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let socket = Path::new(arguments["socket"].as_str().unwrap());
            // The limit on Linux is 108 bytes, and one less for the zero after it.
            assert!(socket.as_os_str().len() < 108, "{socket:?}");
            let folder = fs::metadata(socket.parent().unwrap()).unwrap();
            assert_eq!(folder.permissions().mode() & 0o777, 0o700);
        }
        #[cfg(windows)]
        assert!(arguments["socket"].is_null());
    }

    #[test]
    fn counts_lines_as_the_editor_does() {
        for (source, lines) in [
            ("", 1),
            ("a", 1),
            ("a\n", 2),
            ("a\r\nb", 2),
            ("a\rb\n\nc", 4),
        ] {
            assert_eq!(line_count(source), lines, "{source:?}");
        }
    }

    #[test]
    fn rejects_nonportable_version_ranges_on_every_platform() {
        for version in ["*", ">=3 <4", "3.x || 4.x"] {
            let source = format!("import 'zod@{version}';");
            assert!(parse(&source)
                .err()
                .unwrap()
                .contains("portable npm version"));
        }
    }

    #[test]
    fn distinguishes_require_calls_from_comments_and_strings() {
        let text = "// required\nconst example = 'require(\"helper\")';";
        assert!(!parse(text).unwrap().unwrap().uses_require);
        assert!(
            parse("require (computedPath)")
                .unwrap()
                .unwrap()
                .uses_require
        );
    }

    #[test]
    fn mirrors_versioned_imports_and_exports_by_package() {
        let source = r#"
import { z } from "zod@3";
import type { ZodType } from "zod@3/v3";
export { default } from "@scope/pkg@^1.2.3/subpath";
export type { Item } from "exported-types@next";
type Value = import("imported-types@2").Value;
const dynamic = await import("zod@4");
const fromFile = await import("./files/data@2");
const untouched = "import \"string@1\"";
// import "comment@1";
import fs from "node:fs";
import "@scope/unversioned";
"#;
        let script = parse(source).unwrap().unwrap();
        assert_eq!(
            script.imports.0,
            BTreeMap::from([
                ("@scope/pkg@^1.2.3".into(), "npm:@scope/pkg@^1.2.3".into()),
                (
                    "exported-types@next".into(),
                    "npm:exported-types@next".into()
                ),
                ("imported-types@2".into(), "npm:imported-types@2".into()),
                ("zod@3".into(), "npm:zod@3".into()),
                ("zod@4".into(), "npm:zod@4".into()),
            ])
        );
    }

    #[tokio::test]
    async fn tsconfig_points_codingpad_at_the_helper_declaration() {
        let project = Project::prepare(
            &find_bun(),
            Imports::default(),
            false,
            |_| {},
            Some("http://127.0.0.1:9"),
        )
        .await
        .unwrap();
        let root = project.shadow.root();
        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("tsconfig.json")).unwrap()).unwrap();
        assert_eq!(
            config["compilerOptions"]["paths"]["codingpad"][0],
            "./codingpad.d.ts"
        );
        assert_eq!(config["compilerOptions"]["strict"], true);
        assert_eq!(config["compilerOptions"]["types"], json!([]));
        assert!(config["files"]
            .as_array()
            .unwrap()
            .contains(&json!("globals.d.ts")));
        assert!(root.join("codingpad.d.ts").is_file());
    }

    #[test]
    fn finds_the_executable_behind_the_windows_npm_shim() {
        let directory = tempfile::tempdir().unwrap();
        let packages = directory.path().join("node_modules");
        let binary = packages.join("bun/bin/bun.exe");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::File::create(&binary).unwrap();

        let local = packages.join(".bin");
        std::fs::create_dir(&local).unwrap();
        for shim_directory in [directory.path(), &local] {
            std::fs::File::create(shim_directory.join("bun.cmd")).unwrap();
            assert_eq!(
                bun_in_directory(shim_directory, "bun.exe", true),
                Some(binary.clone())
            );
        }
    }
}
