use codingpad_kernel_core::{
    canonical_script_path, resolve_csharp_debug_adapter,
    secrets::{SecretStore, Vault},
    DebugBreakpoint, DebugEvent, DebugExceptionInfo, DebugStackFrame, KernelEvent, Language,
    RunResult, Supervisor,
};
use std::{
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::{process::Command, sync::mpsc, task::JoinHandle, time::timeout};

fn skip_without_debug_adapter(test_name: &str) -> bool {
    match resolve_csharp_debug_adapter(None) {
        Ok(_) => false,
        Err(reason) => {
            assert!(
                std::env::var("CODINGPAD_REQUIRE_CSHARP_DEBUGGER").as_deref() != Ok("1"),
                "{test_name}: {reason}"
            );
            eprintln!("SKIPPING {test_name}: {reason}");
            true
        }
    }
}

#[tokio::test]
async fn csharp_debug_pauses_at_two_breakpoints_continues_and_run_ignores_breakpoints() {
    if skip_without_debug_adapter(
        "csharp_debug_pauses_at_two_breakpoints_continues_and_run_ignores_breakpoints",
    ) {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("two_breakpoints.cs");
    let source = concat!(
        "var a = 10;\n",
        "var b = a + 5;\n",
        "Console.WriteLine($\"mid:{b}\");\n",
        "var c = b * 2;\n",
        "c.Dump();\n",
    );
    std::fs::write(&script_path, source).unwrap();
    let script_path_str = script_path.to_string_lossy().into_owned();

    let supervisor = Arc::new(Supervisor::default());

    // Run twice under the debugger to confirm breakpoints bind for each run's
    // newly compiled in-memory assembly.
    for iteration in 1..=2 {
        let (tx, mut rx) = mpsc::unbounded_channel::<DebugEvent>();
        let sup = Arc::clone(&supervisor);
        let path_clone = script_path_str.clone();
        let handle = tokio::spawn(async move {
            reported(sup.debug_language_at_with_data(
                "dbg-two",
                source,
                Language::Csharp,
                Some(&path_clone),
                &[2, 4],
                None,
                move |event| {
                    let _ = tx.send(event);
                },
            ))
            .await
        });

        let mut stdout = String::new();
        let mut dumped_values = Vec::new();
        let mut paused_lines = Vec::new();

        // Wait for first pause at line 2.
        timeout(Duration::from_secs(30), async {
            while let Some(event) = rx.recv().await {
                match event {
                    DebugEvent::Kernel {
                        event: KernelEvent { method, params },
                    } => {
                        if method == "stream" && params["stream"] == "stdout" {
                            if let Some(text) = params["text"].as_str() {
                                stdout.push_str(text);
                            }
                        } else if method == "dump" {
                            dumped_values.push(params["node"]["v"].clone());
                        }
                    }
                    DebugEvent::Paused { line, .. } => {
                        paused_lines.push(line);
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("Timed out waiting for first breakpoint");

        assert_eq!(
            paused_lines,
            vec![Some(2)],
            "iteration {iteration}: expected pause on line 2"
        );
        assert!(
            !stdout.contains("mid:15"),
            "iteration {iteration}: line 3 must not have run before continuing from line 2"
        );

        supervisor
            .debug_continue("dbg-two", None)
            .await
            .expect("continue from first breakpoint failed");

        // Wait for second pause at line 4.
        timeout(Duration::from_secs(30), async {
            while let Some(event) = rx.recv().await {
                match event {
                    DebugEvent::Kernel {
                        event: KernelEvent { method, params },
                    } => {
                        if method == "stream" && params["stream"] == "stdout" {
                            if let Some(text) = params["text"].as_str() {
                                stdout.push_str(text);
                            }
                        } else if method == "dump" {
                            dumped_values.push(params["node"]["v"].clone());
                        }
                    }
                    DebugEvent::Paused { line, .. } => {
                        paused_lines.push(line);
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("Timed out waiting for second breakpoint");

        assert_eq!(
            paused_lines,
            vec![Some(2), Some(4)],
            "iteration {iteration}: expected pause on line 4"
        );
        assert!(
            stdout.contains("mid:15"),
            "iteration {iteration}: expected stdout from line 3 before pausing on line 4, got {stdout:?}"
        );

        supervisor
            .debug_continue("dbg-two", None)
            .await
            .expect("continue from second breakpoint failed");

        let result = timeout(Duration::from_secs(30), handle)
            .await
            .expect("Timed out waiting for debug run to finish")
            .expect("debug task panicked")
            .expect("debug run returned error");

        while let Ok(event) = rx.try_recv() {
            if let DebugEvent::Kernel {
                event: KernelEvent { method, params },
            } = event
            {
                if method == "dump" {
                    dumped_values.push(params["node"]["v"].clone());
                }
            }
        }

        assert!(result.ok, "iteration {iteration}: expected ok debug run");
        assert!(!result.stopped);
        assert_eq!(
            dumped_values,
            vec![serde_json::json!(30)],
            "iteration {iteration}: expected final dump of 30"
        );
    }

    // Normal Run on the same script ignores breakpoints and finishes directly.
    let mut run_events = Vec::new();
    let normal = timeout(
        Duration::from_secs(30),
        supervisor.run_language_at(
            "dbg-two",
            source,
            Language::Csharp,
            Some(&script_path_str),
            |event| run_events.push(event),
        ),
    )
    .await
    .expect("Normal run timed out")
    .expect("Normal run failed");
    assert!(normal.ok);
    assert!(run_events
        .iter()
        .any(|event| event.method == "dump" && event.params["node"]["v"] == 30));

    supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_unsaved_script_stop_while_paused_keeps_warm_kernel_intact() {
    if skip_without_debug_adapter(
        "csharp_debug_unsaved_script_stop_while_paused_keeps_warm_kernel_intact",
    ) {
        return;
    }

    assert_stop_keeps_warm_kernel_intact(true).await;
}

#[tokio::test]
async fn csharp_debug_stop_while_running_keeps_warm_kernel_intact() {
    if skip_without_debug_adapter("csharp_debug_stop_while_running_keeps_warm_kernel_intact") {
        return;
    }
    assert_stop_keeps_warm_kernel_intact(false).await;
}

async fn assert_stop_keeps_warm_kernel_intact(paused: bool) {
    let supervisor = Arc::new(Supervisor::default());
    let mut warm_events = Vec::new();
    let warm = timeout(
        Duration::from_secs(30),
        supervisor.run_language(
            "dbg-warm",
            "Cache(\"key\", () => \"warm-value\").Dump();",
            Language::Csharp,
            |event| warm_events.push(event),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(warm.ok);
    assert!(warm_events
        .iter()
        .any(|event| event.method == "dump" && event.params["node"]["v"] == "warm-value"));

    let (run, processes) = start_debug_session(&supervisor, "dbg-warm", paused).await;
    // One deadline covers Stop and the debug invocation returning to the tab.
    let debug_result = timeout(Duration::from_secs(2), async {
        supervisor.stop("dbg-warm").await;
        run.await.unwrap().unwrap()
    })
    .await
    .expect("Debug run did not return within 2 seconds of Stop");
    assert!(debug_result.stopped);
    assert!(!debug_result.ok);
    assert!(!debug_result.cache_cleared);
    processes.assert_exited().await;

    // Warm kernel cache from normal Run must remain completely untouched.
    let mut after_events = Vec::new();
    let after = timeout(
        Duration::from_secs(30),
        supervisor.run_language(
            "dbg-warm",
            "Cache(\"key\", () => \"recomputed\").Dump();",
            Language::Csharp,
            |event| after_events.push(event),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(after.ok);
    assert!(after_events
        .iter()
        .any(|event| event.method == "dump" && event.params["node"]["v"] == "warm-value"));

    supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_close_while_paused_reaps_session_processes() {
    if skip_without_debug_adapter("csharp_debug_close_while_paused_reaps_session_processes") {
        return;
    }

    let supervisor = Arc::new(Supervisor::default());
    let (run, processes) = start_debug_session(&supervisor, "dbg-close", true).await;
    let result = timeout(Duration::from_secs(2), async {
        supervisor.close("dbg-close").await;
        run.await.unwrap()
    })
    .await
    .expect("Closing the paused tab hung");

    assert_eq!(result.unwrap_err(), "Script was closed");
    processes.assert_exited().await;
    supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_shutdown_reaps_active_session_processes() {
    if skip_without_debug_adapter("csharp_debug_shutdown_reaps_active_session_processes") {
        return;
    }

    let supervisor = Arc::new(Supervisor::default());
    let (paused, paused_processes) = start_debug_session(&supervisor, "dbg-paused", true).await;
    let (running, running_processes) = start_debug_session(&supervisor, "dbg-running", false).await;
    timeout(Duration::from_secs(2), async {
        supervisor.shutdown().await;
        assert!(paused.await.unwrap().unwrap().stopped);
        assert!(running.await.unwrap().unwrap().stopped);
    })
    .await
    .expect("Shutting down with active debug sessions hung");
    paused_processes.assert_exited().await;
    running_processes.assert_exited().await;
}

async fn start_debug_session(
    supervisor: &Arc<Supervisor>,
    script_id: &'static str,
    paused: bool,
) -> (JoinHandle<Result<RunResult, String>>, DebugProcesses) {
    let source = "Environment.ProcessId.Dump();\nSystem.Threading.Thread.Sleep(Timeout.Infinite);";
    let breakpoints: &[u32] = if paused { &[2] } else { &[] };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let supervisor = Arc::clone(supervisor);
    let run = tokio::spawn(async move {
        reported(supervisor.debug_language_at_with_data(
            script_id,
            source,
            Language::Csharp,
            None,
            breakpoints,
            None,
            move |event| {
                let _ = tx.send(event);
            },
        ))
        .await
    });

    let kernel = timeout(Duration::from_secs(30), async {
        let mut kernel = None;
        let mut ready = !paused;
        while let Some(event) = rx.recv().await {
            match event {
                DebugEvent::Kernel { event } if event.method == "dump" => {
                    kernel = Some(event.params["node"]["v"].as_u64().unwrap() as u32);
                }
                DebugEvent::Paused { line, .. } if paused => {
                    assert_eq!(line, Some(2));
                    ready = true;
                }
                _ => {}
            }
            // DAP and kernel notifications arrive over different channels.
            if let Some(pid) = kernel.filter(|_| ready) {
                return pid;
            }
        }
        panic!("Debug run ended before reaching its expected state");
    })
    .await
    .expect("Timed out waiting for the debug session");

    let adapter = parent_process_id(kernel)
        .await
        .expect("Debug kernel must be alive");
    assert_eq!(
        parent_process_id(adapter).await,
        Some(std::process::id()),
        "Debug kernel's parent must be the adapter started by this test process"
    );
    (run, DebugProcesses { adapter, kernel })
}

struct DebugProcesses {
    adapter: u32,
    kernel: u32,
}

impl DebugProcesses {
    async fn assert_exited(self) {
        for (name, pid) in [("adapter", self.adapter), ("debug kernel", self.kernel)] {
            assert_eq!(
                parent_process_id(pid).await,
                None,
                "{name} (PID {pid}) survived session teardown"
            );
        }
    }
}

async fn parent_process_id(pid: u32) -> Option<u32> {
    #[cfg(unix)]
    let mut command = Command::new("ps");
    #[cfg(unix)]
    command.args(["-o", "ppid=", "-p", &pid.to_string()]);
    #[cfg(windows)]
    let mut command = Command::new("powershell.exe");
    #[cfg(windows)]
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &format!("(Get-CimInstance Win32_Process -Filter 'ProcessId = {pid}').ParentProcessId"),
    ]);
    let output = command
        .output()
        .await
        .expect("Could not query process tree");
    let parent = std::str::from_utf8(&output.stdout).unwrap().trim();
    #[cfg(unix)]
    if !output.status.success() {
        assert_eq!(output.status.code(), Some(1));
        assert!(parent.is_empty() && output.stderr.is_empty());
    }
    #[cfg(windows)]
    assert!(output.status.success(), "{:?}", output.stderr);
    (!parent.is_empty()).then(|| parent.parse().expect("Invalid parent process ID"))
}

#[tokio::test]
async fn csharp_saved_script_errors_preserve_real_path_and_script_flag() {
    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("real_path_error.cs");
    let source = "var a = 1;\nthrow new InvalidOperationException(\"boom\");\n";
    std::fs::write(&script_path, source).unwrap();
    let path_str = script_path.to_string_lossy().into_owned();

    let supervisor = Supervisor::default();
    let mut events = Vec::new();
    let result = timeout(
        Duration::from_secs(30),
        supervisor.run_language_at(
            "saved-err",
            source,
            Language::Csharp,
            Some(&path_str),
            |e| events.push(e),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!result.ok);
    let error_dump = events
        .iter()
        .find(|event| event.method == "dump" && event.params["node"]["kind"] == "error")
        .expect("Expected error dump");
    let frames = error_dump.params["node"]["traceback"].as_array().unwrap();
    assert!(!frames.is_empty());
    assert_eq!(frames[0]["line"], 2);
    assert_eq!(frames[0]["script"], true);
    let expected = canonical_script_path(&script_path)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(frames[0]["file"], expected);

    // Other languages return a clear error instead of starting a session.
    let unsupported = supervisor
        .debug_language_at_with_data(
            "ts-1",
            "console.log(1)",
            Language::Typescript,
            None,
            &[1],
            None,
            |_| {},
        )
        .await
        .unwrap_err();
    assert!(unsupported.contains("C#"));

    supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_retains_kernel_for_expand_paging_export_and_returns_to_warm_on_run() {
    if skip_without_debug_adapter(
        "csharp_debug_retains_kernel_for_expand_paging_export_and_returns_to_warm_on_run",
    ) {
        return;
    }

    let supervisor = Arc::new(Supervisor::default());

    // 1. Prime the warm kernel with a cached value and a lazy dump handle.
    let mut warm_events = Vec::new();
    let warm = timeout(
        Duration::from_secs(30),
        supervisor.run_language(
            "dbg-expand",
            concat!(
                "Cache(\"k\", () => \"warm-cache\").Dump();\n",
                "new WarmItem().Dump();\n",
                "class WarmItem { public string Value => \"from-warm\"; }\n",
            ),
            Language::Csharp,
            |event| warm_events.push(event),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(warm.ok);
    let warm_dumps: Vec<_> = warm_events
        .iter()
        .filter(|event| event.method == "dump")
        .map(|event| &event.params["node"])
        .collect();
    let warm_handle = warm_dumps[1]["fields"][0]["value"]["handle"]
        .as_str()
        .expect("expected warm lazy handle")
        .to_owned();

    // 2. Run Debug with a lazy property getter and a 120-row table (2 pages).
    let debug_source = concat!(
        "var item = new DebugItem();\n",
        "item.Dump();\n",
        "Enumerable.Range(1, 120).Select(n => new { Index = n, Label = $\"row-{n}\" }).Dump();\n",
        "class DebugItem { public int Answer => 1234; }\n",
    );
    let mut debug_events = Vec::new();
    let debug_result = timeout(
        Duration::from_secs(30),
        supervisor.debug_language_at_with_data(
            "dbg-expand",
            debug_source,
            Language::Csharp,
            None,
            &[],
            None,
            |event| debug_events.push(event),
        ),
    )
    .await
    .expect("debug run timed out")
    .expect("debug run failed");
    assert!(debug_result.ok);

    let debug_dumps: Vec<_> = debug_events
        .iter()
        .filter_map(|event| match event {
            DebugEvent::Kernel {
                event: KernelEvent { method, params },
            } if method == "dump" => Some(&params["node"]),
            _ => None,
        })
        .collect();
    assert_eq!(debug_dumps.len(), 2, "expected object + table dumps");
    let lazy_prop_handle = debug_dumps[0]["fields"][0]["value"]["handle"]
        .as_str()
        .expect("expected debug lazy property handle")
        .to_owned();
    let table_handle = debug_dumps[1]["handle"]
        .as_str()
        .expect("expected debug table handle")
        .to_owned();

    // Expand the lazy property after the debug run has finished.
    let expanded = timeout(
        Duration::from_secs(10),
        supervisor.expand("dbg-expand", &lazy_prop_handle, None, None),
    )
    .await
    .expect("expand timed out")
    .expect("expand on retained debug kernel failed");
    assert_eq!(expanded.node["kind"], "primitive");
    assert_eq!(expanded.node["v"], 1234);

    // Page the table on the retained debug kernel.
    let page2 = timeout(
        Duration::from_secs(10),
        supervisor.expand("dbg-expand", &table_handle, Some("100"), Some(100)),
    )
    .await
    .expect("table paging timed out")
    .expect("table paging on retained debug kernel failed");
    assert_eq!(page2.node["rows"].as_array().unwrap().len(), 20);
    assert_eq!(page2.node["rows"][0][0]["v"], 101);

    // Export rows from the retained debug kernel.
    let exported = timeout(
        Duration::from_secs(10),
        supervisor.export_page("dbg-expand", &table_handle, None, 1000),
    )
    .await
    .expect("export_page timed out")
    .expect("export_page on retained debug kernel failed");
    assert_eq!(exported.rows.len(), 120);

    // 3. Stop a debug run while paused -> debug kernel is killed and expand
    // MUST NOT fall back to the warm kernel (even with a valid warm handle).
    let pause_source = "var x = 1;\nvar y = x + 1;\ny.Dump();\n";
    let (tx, mut rx) = mpsc::unbounded_channel::<DebugEvent>();
    let sup = Arc::clone(&supervisor);
    let stop_handle = tokio::spawn(async move {
        reported(sup.debug_language_at_with_data(
            "dbg-expand",
            pause_source,
            Language::Csharp,
            None,
            &[2],
            None,
            move |event| {
                let _ = tx.send(event);
            },
        ))
        .await
    });
    timeout(Duration::from_secs(30), async {
        while let Some(event) = rx.recv().await {
            if matches!(event, DebugEvent::Paused { .. }) {
                break;
            }
        }
    })
    .await
    .expect("timed out waiting for pause");
    supervisor.stop("dbg-expand").await;
    let stopped_res = stop_handle.await.unwrap().unwrap();
    assert!(stopped_res.stopped);

    let err = supervisor
        .expand("dbg-expand", &warm_handle, None, None)
        .await
        .unwrap_err();
    assert!(
        err.contains("no longer available"),
        "debug results must never route handles to the warm kernel; got {err:?}"
    );

    // 4. A following normal Run discards any debug state, preserves the warm
    // cache, and routes lazy dumps to the warm kernel again.
    let mut after_events = Vec::new();
    let after = timeout(
        Duration::from_secs(30),
        supervisor.run_language(
            "dbg-expand",
            concat!(
                "Cache(\"k\", () => \"recomputed\").Dump();\n",
                "new AfterItem().Dump();\n",
                "class AfterItem { public string Value => \"back-on-warm\"; }\n",
            ),
            Language::Csharp,
            |event| after_events.push(event),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(after.ok);
    let after_dumps: Vec<_> = after_events
        .iter()
        .filter(|event| event.method == "dump")
        .map(|event| &event.params["node"])
        .collect();
    assert_eq!(after_dumps[0]["v"], "warm-cache");
    let after_handle = after_dumps[1]["fields"][0]["value"]["handle"]
        .as_str()
        .unwrap();
    let warm_expanded = supervisor
        .expand("dbg-expand", after_handle, None, None)
        .await
        .expect("expand after normal Run should route to warm kernel");
    assert_eq!(warm_expanded.node["v"], "back-on-warm");

    // 5. Reset discards a retained debug kernel too.
    let mut reset_events = Vec::new();
    let reset_dbg = timeout(
        Duration::from_secs(30),
        supervisor.debug_language_at_with_data(
            "dbg-expand",
            "new ResetItem().Dump();\nclass ResetItem { public int N => 7; }\n",
            Language::Csharp,
            None,
            &[],
            None,
            |event| reset_events.push(event),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(reset_dbg.ok);
    let reset_handle = reset_events
        .iter()
        .find_map(|event| match event {
            DebugEvent::Kernel {
                event: KernelEvent { method, params },
            } if method == "dump" => params["node"]["fields"][0]["value"]["handle"]
                .as_str()
                .map(ToOwned::to_owned),
            _ => None,
        })
        .unwrap();
    supervisor.reset("dbg-expand").await.unwrap();
    let after_reset = supervisor
        .expand("dbg-expand", &reset_handle, None, None)
        .await
        .unwrap_err();
    assert!(after_reset.contains("no longer available"));

    supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_applies_breakpoints_toggled_during_startup() {
    if skip_without_debug_adapter("csharp_debug_applies_breakpoints_toggled_during_startup") {
        return;
    }

    struct GatedVault {
        entered: StdMutex<Option<std::sync::mpsc::Sender<()>>>,
        release: StdMutex<Option<std::sync::mpsc::Receiver<()>>>,
    }
    impl Vault for GatedVault {
        fn get(&self, name: &str) -> Result<Option<String>, String> {
            if let Some(tx) = self.entered.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
            Ok(Some(format!("val-{name}")))
        }
        fn set(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn delete(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    let data_dir = tempfile::tempdir().unwrap();
    std::fs::write(data_dir.path().join("secrets.json"), "[\"api_key\"]").unwrap();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let vault = Arc::new(GatedVault {
        entered: StdMutex::new(Some(entered_tx)),
        release: StdMutex::new(Some(release_rx)),
    });
    let store = Arc::new(SecretStore::with_vault(data_dir.path(), vault));
    let supervisor = Arc::new(Supervisor::with_data_dir_and_secrets(
        data_dir.path().to_path_buf(),
        store,
    ));

    let source = concat!(
        "var k = Secret(\"api_key\");\n",
        "var outVal = k + \"!\";\n",
        "outVal.Dump();\n",
    );
    let (tx, mut rx) = mpsc::unbounded_channel::<DebugEvent>();
    let sup = Arc::clone(&supervisor);
    let handle = tokio::spawn(async move {
        reported(sup.debug_language_at_with_data(
            "dbg-queued",
            source,
            Language::Csharp,
            None,
            &[],
            None,
            move |event| {
                let _ = tx.send(event);
            },
        ))
        .await
    });

    // Wait until debug startup is inside secret resolution (before DAP starts),
    // then toggle line 2 while the session is still starting.
    tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .expect("debug startup never entered secret resolution");
    supervisor
        .debug_set_breakpoints("dbg-queued", &[2.into()])
        .await
        .expect("debug_set_breakpoints during startup should succeed");
    let _ = release_tx.send(());

    let paused_line = timeout(Duration::from_secs(30), async {
        while let Some(event) = rx.recv().await {
            if let DebugEvent::Paused { line, .. } = event {
                return line;
            }
        }
        None
    })
    .await
    .expect("timed out waiting for breakpoint queued during startup");
    assert_eq!(paused_line, Some(2));

    supervisor
        .debug_continue("dbg-queued", None)
        .await
        .expect("continue after startup breakpoint failed");
    let result = timeout(Duration::from_secs(30), handle)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(result.ok);

    let mut dumps = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let DebugEvent::Kernel {
            event: KernelEvent { method, params },
        } = event
        {
            if method == "dump" {
                dumps.push(params["node"]["v"].clone());
            }
        }
    }
    assert_eq!(dumps, vec![serde_json::json!("val-api_key!")]);

    supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_matches_run_working_directory_and_script_nuget_discovery() {
    if skip_without_debug_adapter(
        "csharp_debug_matches_run_working_directory_and_script_nuget_discovery",
    ) {
        return;
    }

    let workspace = tempfile::tempdir().unwrap();
    std::fs::create_dir(workspace.path().join("feed")).unwrap();
    std::fs::create_dir(workspace.path().join("scripts")).unwrap();
    std::fs::write(
        workspace.path().join("NuGet.Config"),
        r#"<configuration><packageSources><clear /><add key="local" value="feed" /></packageSources></configuration>"#,
    )
    .unwrap();
    let script_path = workspace.path().join("scripts").join("cwd_check.cs");
    let source = "Environment.CurrentDirectory.Dump();\n";
    std::fs::write(&script_path, source).unwrap();
    let script_path_str = script_path.to_string_lossy().into_owned();

    let supervisor = Supervisor::default();

    let mut run_events = Vec::new();
    let run_res = timeout(
        Duration::from_secs(30),
        supervisor.run_language_at(
            "cwd-parity",
            source,
            Language::Csharp,
            Some(&script_path_str),
            |e| run_events.push(e),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(run_res.ok);
    let run_cwd = run_events
        .iter()
        .find(|e| e.method == "dump")
        .unwrap()
        .params["node"]["v"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut dbg_events = Vec::new();
    let dbg_res = timeout(
        Duration::from_secs(30),
        supervisor.debug_language_at_with_data(
            "cwd-parity",
            source,
            Language::Csharp,
            Some(&script_path_str),
            &[],
            None,
            |e| dbg_events.push(e),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(dbg_res.ok);
    let dbg_cwd = dbg_events
        .iter()
        .find_map(|event| match event {
            DebugEvent::Kernel {
                event: KernelEvent { method, params },
            } if method == "dump" => params["node"]["v"].as_str().map(ToOwned::to_owned),
            _ => None,
        })
        .unwrap();

    assert_eq!(
        dbg_cwd, run_cwd,
        "Debug must use the same working directory as Run"
    );

    // NuGet config discovery still uses the saved script's directory via `path`.
    let mut nuget_events = Vec::new();
    let nuget_res = timeout(
        Duration::from_secs(30),
        supervisor.debug_language_at_with_data(
            "cwd-parity",
            "#:package Missing.CodingPad.Package@1.0.0\nConsole.WriteLine(\"nope\");\n",
            Language::Csharp,
            Some(&script_path_str),
            &[],
            None,
            |e| nuget_events.push(e),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!nuget_res.ok);
    assert!(nuget_events.iter().any(|event| matches!(
        event,
        DebugEvent::Kernel {
            event: KernelEvent { method, params },
        } if method == "dump"
            && params["node"]["message"]
                .as_str()
                .is_some_and(|text| text.contains("NU1101"))
    )));

    supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_applies_breakpoints_toggled_during_reserved_preparation() {
    if skip_without_debug_adapter(
        "csharp_debug_applies_breakpoints_toggled_during_reserved_preparation",
    ) {
        return;
    }

    let supervisor = Arc::new(Supervisor::default());
    let source = concat!("var x = 20;\n", "var y = x + 22;\n", "y.Dump();\n",);

    let (prep_started_tx, prep_started_rx) = tokio::sync::oneshot::channel();
    let (prep_release_tx, prep_release_rx) = tokio::sync::oneshot::channel();
    let (tx, mut rx) = mpsc::unbounded_channel::<DebugEvent>();

    let sup = Arc::clone(&supervisor);
    let handle = tokio::spawn(async move {
        let reservation = sup
            .reserve_debug_session("dbg-prelaunch", Language::Csharp, &[])
            .await?;
        let Some(()) = reservation
            .prepare(async {
                let _ = prep_started_tx.send(());
                let _ = prep_release_rx.await;
            })
            .await
        else {
            return Ok(codingpad_kernel_core::RunResult {
                ok: false,
                stopped: true,
                cache_cleared: false,
            });
        };
        sup.debug_reserved_language_at_with_data(reservation, source, None, None, move |event| {
            let _ = tx.send(event);
        })
        .await
    });

    // Wait until the reservation is held inside the simulated slow data-context phase.
    timeout(Duration::from_secs(5), prep_started_rx)
        .await
        .expect("timed out waiting for preparation phase")
        .unwrap();

    // A duplicate launch during preparation must be refused immediately.
    let duplicate = supervisor
        .reserve_debug_session("dbg-prelaunch", Language::Csharp, &[])
        .await
        .err()
        .expect("duplicate reservation during preparation should fail");
    assert!(
        duplicate.contains("already running"),
        "unexpected duplicate error: {duplicate:?}"
    );

    // Toggle line 2 BEFORE debug_reserved_language_at_with_data is called.
    supervisor
        .debug_set_breakpoints("dbg-prelaunch", &[2.into()])
        .await
        .expect("debug_set_breakpoints during reserved preparation should succeed");

    // Let preparation finish and launch the debug session.
    let _ = prep_release_tx.send(());

    let paused_line = timeout(Duration::from_secs(30), async {
        while let Some(event) = rx.recv().await {
            if let DebugEvent::Paused { line, .. } = event {
                return line;
            }
        }
        None
    })
    .await
    .expect("timed out waiting for breakpoint toggled during reserved preparation");
    assert_eq!(paused_line, Some(2));

    supervisor
        .debug_continue("dbg-prelaunch", None)
        .await
        .expect("continue after pre-launch breakpoint failed");

    let result = timeout(Duration::from_secs(30), handle)
        .await
        .expect("debug task timed out")
        .expect("debug task panicked")
        .expect("debug run returned error");
    assert!(result.ok);
    assert!(!result.stopped);

    let mut dumps = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let DebugEvent::Kernel {
            event: KernelEvent { method, params },
        } = event
        {
            if method == "dump" {
                dumps.push(params["node"]["v"].clone());
            }
        }
    }
    assert_eq!(dumps, vec![serde_json::json!(42)]);

    supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_reservation_clears_on_drop_and_stop_during_preparation() {
    if skip_without_debug_adapter(
        "csharp_debug_reservation_clears_on_drop_and_stop_during_preparation",
    ) {
        return;
    }

    let supervisor = Arc::new(Supervisor::default());

    // 1. Early return / preparation error drops the reservation and frees the slot.
    {
        let _reservation = supervisor
            .reserve_debug_session("dbg-cleanup", Language::Csharp, &[])
            .await
            .expect("initial reservation should succeed");
        let duplicate = supervisor
            .reserve_debug_session("dbg-cleanup", Language::Csharp, &[])
            .await
            .err()
            .expect("duplicate reservation while guard is held should fail");
        assert!(duplicate.contains("already running"));
    }

    // 2. Stop during a slow preparation phase cancels promptly and frees the slot.
    let (prep_started_tx, prep_started_rx) = tokio::sync::oneshot::channel();
    let sup = Arc::clone(&supervisor);
    let stopped_task = tokio::spawn(async move {
        let reservation = sup
            .reserve_debug_session("dbg-cleanup", Language::Csharp, &[])
            .await?;
        let prepared = reservation
            .prepare(async {
                let _ = prep_started_tx.send(());
                std::future::pending::<()>().await;
            })
            .await;
        Ok::<_, String>(prepared.is_none())
    });

    timeout(Duration::from_secs(5), prep_started_rx)
        .await
        .expect("timed out waiting for preparation")
        .unwrap();

    timeout(Duration::from_secs(5), supervisor.stop("dbg-cleanup"))
        .await
        .expect("Stop during reserved preparation hung");

    let cancelled = timeout(Duration::from_secs(5), stopped_task)
        .await
        .expect("stopped preparation task did not finish")
        .expect("stopped preparation task panicked")
        .expect("reservation returned error");
    assert!(cancelled, "prepare should return None when stopped");

    // 3. A subsequent Debug run on the same script_id must not be refused.
    let mut events = Vec::new();
    let next = timeout(
        Duration::from_secs(30),
        supervisor.debug_language_at_with_data(
            "dbg-cleanup",
            "99.Dump();\n",
            Language::Csharp,
            None,
            &[],
            None,
            |event| events.push(event),
        ),
    )
    .await
    .expect("subsequent debug run timed out")
    .expect("subsequent debug run should not be refused");
    assert!(next.ok);
    assert!(events.iter().any(|event| matches!(
        event,
        DebugEvent::Kernel {
            event: KernelEvent { method, params },
        } if method == "dump" && params["node"]["v"] == 99
    )));

    supervisor.shutdown().await;
}

/// Print how a debug run ended. A run that ends early, as when its kernel does
/// not connect, otherwise only shows as a closed event channel.
async fn reported<T: std::fmt::Debug>(
    run: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let result = run.await;
    println!("debug run ended: {result:?}");
    result
}

struct PausedSnapshot {
    thread_id: i64,
    generation: u64,
    line: Option<u32>,
    source: Option<String>,
    reason: String,
    frames: Vec<DebugStackFrame>,
    all_frames: Vec<DebugStackFrame>,
    exception: Option<DebugExceptionInfo>,
}

async fn next_pause(
    rx: &mut mpsc::UnboundedReceiver<DebugEvent>,
    dumps: &mut Vec<serde_json::Value>,
    raw_stopped_count: &mut usize,
) -> PausedSnapshot {
    wait_for_pause(rx, dumps, raw_stopped_count, Duration::from_secs(30)).await
}

async fn wait_for_pause(
    rx: &mut mpsc::UnboundedReceiver<DebugEvent>,
    dumps: &mut Vec<serde_json::Value>,
    raw_stopped_count: &mut usize,
    wait: Duration,
) -> PausedSnapshot {
    timeout(wait, async {
        // What the run said, for when it ends without pausing.
        let mut seen = Vec::new();
        while let Some(event) = rx.recv().await {
            if !matches!(&event, DebugEvent::Kernel { event } if event.method == "dump") {
                seen.push(format!("{event:?}"));
            }
            match event {
                DebugEvent::Kernel {
                    event: KernelEvent { method, params },
                } if method == "dump" => {
                    dumps.push(params["node"]["v"].clone());
                }
                DebugEvent::Dap { event, .. } if event == "stopped" => {
                    *raw_stopped_count += 1;
                }
                DebugEvent::Paused {
                    thread_id,
                    generation,
                    line,
                    source,
                    reason,
                    frames,
                    all_frames,
                    exception,
                } => {
                    return PausedSnapshot {
                        thread_id,
                        generation,
                        line,
                        source,
                        reason,
                        frames,
                        all_frames,
                        exception,
                    };
                }
                _ => {}
            }
        }
        panic!("Debug event channel closed before next pause, after {seen:#?}");
    })
    .await
    .expect("Timed out waiting for next pause")
}

#[tokio::test]
async fn csharp_debug_step_over_into_out_jmc_dump_bcl_and_top_level_finish() {
    if skip_without_debug_adapter(
        "csharp_debug_step_over_into_out_jmc_dump_bcl_and_top_level_finish",
    ) {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("stepping.cs");
    let source = concat!(
        "var a = 10;\n",               // 1
        "var b = Add(a, 5);\n",        // 2  <- breakpoint
        "var c = int.Parse(\"7\");\n", // 3  <- step into BCL must stay in script
        "b.Dump();\n",                 // 4  <- step into Dump() must stay in script
        "var total = b + c;\n",        // 5
        "total.Dump();\n",             // 6  <- step out at top level finishes run
        "int Add(int x, int y)\n",     // 7
        "{\n",                         // 8
        "    var sum = x + y;\n",      // 9
        "    return sum;\n",           // 10
        "}\n",                         // 11
    );
    std::fs::write(&script_path, source).unwrap();
    let script_path_str = script_path.to_string_lossy().into_owned();
    let expected_source = canonical_script_path(&script_path)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let supervisor = Arc::new(Supervisor::default());
    let (tx, mut rx) = mpsc::unbounded_channel::<DebugEvent>();
    let sup = Arc::clone(&supervisor);
    let path_clone = script_path_str.clone();
    let handle = tokio::spawn(async move {
        reported(sup.debug_language_at_with_data(
            "dbg-step",
            source,
            Language::Csharp,
            Some(&path_clone),
            &[2],
            None,
            move |event| {
                let _ = tx.send(event);
            },
        ))
        .await
    });

    let mut dumps = Vec::new();
    let mut raw_stops = 0usize;

    // 1. Breakpoint at line 2 (`var b = Add(a, 5);`).
    let p1 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert_eq!(p1.line, Some(2));
    assert_eq!(p1.source.as_deref(), Some(expected_source.as_str()));
    assert_eq!(p1.reason, "breakpoint");
    assert_eq!(
        p1.frames
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        vec!["<top-level>"]
    );
    assert!(p1.frames.iter().all(|f| f.script));
    assert!(
        p1.all_frames.iter().any(|f| !f.script),
        "expected external kernel/runtime frames in all_frames"
    );

    // 2. Step Into `Add(a, 5)` -> lands inside `Add` (lines 8..=10) with 2 script frames on stack.
    supervisor
        .debug_step_into("dbg-step", Some(p1.thread_id))
        .await
        .expect("step into Add failed");
    let p2 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert!(
        matches!(p2.line, Some(8..=10)),
        "expected step into Add (lines 8-10), got {:?}",
        p2.line
    );
    assert!(p2.frames.iter().all(|f| f.script));
    assert_eq!(
        p2.frames
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Add()", "<top-level>"]
    );
    assert!(p2.all_frames.len() > p2.frames.len());

    // 3. Step Over inside `Add` -> advances to next line inside `Add`.
    supervisor
        .debug_step_over("dbg-step", Some(p2.thread_id))
        .await
        .expect("step over inside Add failed");
    let p3 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert!(
        matches!(p3.line, Some(9..=11)) && p3.line > p2.line,
        "expected step over to advance inside Add from {:?}, got {:?}",
        p2.line,
        p3.line
    );

    // 4. Step Out of `Add` -> returns to top-level (line 2 or 3).
    supervisor
        .debug_step_out("dbg-step", Some(p3.thread_id))
        .await
        .expect("step out of Add failed");
    let mut current = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert!(
        matches!(current.line, Some(2 | 3)),
        "expected return to top-level line 2 or 3, got {:?}",
        current.line
    );
    assert_eq!(current.frames.len(), 1);
    if current.line == Some(2) {
        supervisor
            .debug_step_over("dbg-step", Some(current.thread_id))
            .await
            .expect("step over line 2 failed");
        current = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    }
    assert_eq!(current.line, Some(3), "expected line 3 (int.Parse)");

    // 5. Step Into `.NET BCL` (`int.Parse("7")`) -> steps over to line 4 without leaving the script.
    supervisor
        .debug_step_into("dbg-step", Some(current.thread_id))
        .await
        .expect("step into int.Parse failed");
    let after_bcl = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert_eq!(after_bcl.source.as_deref(), Some(expected_source.as_str()));
    assert_eq!(
        after_bcl.line,
        Some(4),
        "step into BCL should step over to line 4"
    );

    // 6. Step Into `b.Dump()` -> steps over to line 5 without leaving the script.
    supervisor
        .debug_step_into("dbg-step", Some(after_bcl.thread_id))
        .await
        .expect("step into Dump() failed");
    let after_dump = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert_eq!(after_dump.source.as_deref(), Some(expected_source.as_str()));
    assert_eq!(
        after_dump.line,
        Some(5),
        "step into Dump() must step over to line 5"
    );

    // 7. Step Out at top-level -> must finish the run cleanly without pausing in kernel code.
    supervisor
        .debug_step_out("dbg-step", Some(after_dump.thread_id))
        .await
        .expect("step out at top-level failed");

    let result = timeout(Duration::from_secs(30), handle)
        .await
        .expect("Timed out waiting for debug run to finish after top-level step out")
        .expect("debug task panicked")
        .expect("debug run returned error");
    assert!(result.ok);
    assert!(!result.stopped);

    while let Ok(event) = rx.try_recv() {
        match event {
            DebugEvent::Paused { line, source, .. } => {
                panic!(
                    "Unexpected pause after top-level step out: line={line:?}, source={source:?}"
                );
            }
            DebugEvent::Kernel {
                event: KernelEvent { method, params },
            } if method == "dump" => {
                dumps.push(params["node"]["v"].clone());
            }
            _ => {}
        }
    }
    assert_eq!(dumps, vec![serde_json::json!(15), serde_json::json!(22)]);

    supervisor.shutdown().await;
}

/// Pack `code` as version 1.0.0 of `id` into a feed under `root`, which scripts
/// in or below `root` restore from. Works offline.
fn local_package(root: &std::path::Path, id: &str, code: &str) {
    let feed = root.join("feed");
    let pkg_dir = root.join("pkg");
    std::fs::create_dir_all(&feed).unwrap();
    std::fs::create_dir_all(&pkg_dir).unwrap();

    // Detect active SDK major version so `dotnet pack` works completely offline.
    let sdk_ver = std::process::Command::new("dotnet")
        .arg("--version")
        .output()
        .expect("dotnet --version failed");
    assert!(sdk_ver.status.success());
    let sdk_major = String::from_utf8_lossy(&sdk_ver.stdout)
        .trim()
        .split('.')
        .next()
        .unwrap_or("10")
        .to_owned();

    let project = pkg_dir.join(format!("{id}.csproj"));
    std::fs::write(
        &project,
        format!(
            "<Project Sdk=\"Microsoft.NET.Sdk\">\
             <PropertyGroup>\
             <TargetFramework>net{sdk_major}.0</TargetFramework>\
             <PackageId>{id}</PackageId>\
             <Version>1.0.0</Version>\
             <DebugType>embedded</DebugType>\
             </PropertyGroup>\
             </Project>"
        ),
    )
    .unwrap();
    std::fs::write(pkg_dir.join("Code.cs"), code).unwrap();

    let pack = std::process::Command::new("dotnet")
        .args([
            "pack",
            project.to_str().unwrap(),
            "-c",
            "Debug",
            "-o",
            feed.to_str().unwrap(),
        ])
        .output()
        .expect("dotnet pack failed");
    assert!(
        pack.status.success(),
        "dotnet pack failed:\n{}\n{}",
        String::from_utf8_lossy(&pack.stdout),
        String::from_utf8_lossy(&pack.stderr)
    );

    std::fs::write(
        root.join("NuGet.Config"),
        format!(
            "<configuration><packageSources><clear /><add key=\"local\" value=\"{}\" /></packageSources></configuration>",
            feed.display()
        ),
    )
    .unwrap();
}

#[tokio::test]
async fn csharp_debug_step_into_nuget_package_with_pdb_stays_in_script() {
    if skip_without_debug_adapter("csharp_debug_step_into_nuget_package_with_pdb_stays_in_script") {
        return;
    }

    let workspace = tempfile::tempdir().unwrap();
    let scripts_dir = workspace.path().join("scripts");
    std::fs::create_dir_all(&scripts_dir).unwrap();
    local_package(
        workspace.path(),
        "CodingPad.Test.JmcPkg",
        "namespace JmcPkg;\npublic static class MathHelper\n{\n    public static int DoubleIt(int x)\n    {\n        var result = x * 2;\n        return result;\n    }\n}\n",
    );

    let script_path = scripts_dir.join("nuget_jmc.cs");
    let source = concat!(
        "#:package CodingPad.Test.JmcPkg@1.0.0\n",            // 1
        "var input = 21;\n",                                  // 2
        "var doubled = JmcPkg.MathHelper.DoubleIt(input);\n", // 3 <- breakpoint, step into NuGet!
        "var bumped = Helpers.LocalBump(JmcPkg.MathHelper.DoubleIt(3));\n", // 4 <- skips NuGet, enters LocalBump!
        "Math.Max(doubled, bumped);\n", // 5 <- auto-dumped final call; step over finishes run
        "class Helpers\n",              // 6
        "{\n",                          // 7
        "    public static int LocalBump(int n)\n", // 8
        "    {\n",                      // 9
        "        return n + 1;\n",      // 10
        "    }\n",                      // 11
        "}\n",                          // 12
    );
    std::fs::write(&script_path, source).unwrap();
    let script_path_str = script_path.to_string_lossy().into_owned();
    let expected_source = canonical_script_path(&script_path)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let supervisor = Arc::new(Supervisor::default());
    let (tx, mut rx) = mpsc::unbounded_channel::<DebugEvent>();
    let sup = Arc::clone(&supervisor);
    let path_clone = script_path_str.clone();
    let handle = tokio::spawn(async move {
        reported(sup.debug_language_at_with_data(
            "dbg-nuget",
            source,
            Language::Csharp,
            Some(&path_clone),
            &[3],
            None,
            move |event| {
                let _ = tx.send(event);
            },
        ))
        .await
    });

    let mut dumps = Vec::new();
    let mut raw_stops = 0usize;

    let p1 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert_eq!(p1.line, Some(3));
    assert_eq!(p1.source.as_deref(), Some(expected_source.as_str()));

    // Step Into NuGet method (built in Debug with embedded PDB): must step over directly to line 4.
    supervisor
        .debug_step_into("dbg-nuget", Some(p1.thread_id))
        .await
        .expect("step into NuGet call failed");
    let p2 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert_eq!(p2.source.as_deref(), Some(expected_source.as_str()));
    assert_eq!(
        p2.line,
        Some(4),
        "step into NuGet package must step over directly to line 4"
    );

    // Step Into `Helpers.LocalBump(DoubleIt(3))`: skips NuGet `DoubleIt` and enters user `Helpers.LocalBump`.
    supervisor
        .debug_step_into("dbg-nuget", Some(p2.thread_id))
        .await
        .expect("step into Helpers.LocalBump(DoubleIt(3)) failed");
    let p3 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert_eq!(p3.source.as_deref(), Some(expected_source.as_str()));
    assert!(
        matches!(p3.line, Some(9 | 10)),
        "expected step into to skip NuGet arg and enter Helpers.LocalBump (lines 9-10), got {:?}",
        p3.line
    );
    assert_eq!(
        p3.frames
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Helpers.LocalBump()", "<top-level>"]
    );

    // Step Out of LocalBump -> back to line 4 (or 5), then reach auto-dumped line 5.
    supervisor
        .debug_step_out("dbg-nuget", Some(p3.thread_id))
        .await
        .expect("step out of LocalBump failed");
    let mut p4 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    if p4.line == Some(4) {
        supervisor
            .debug_step_over("dbg-nuget", Some(p4.thread_id))
            .await
            .unwrap();
        p4 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    }
    assert_eq!(p4.line, Some(5));

    // Step over the auto-dumped last line -> finishes cleanly without pausing in Dump() or kernel code.
    supervisor
        .debug_step_over("dbg-nuget", Some(p4.thread_id))
        .await
        .expect("step over last line failed");

    let result = timeout(Duration::from_secs(30), handle)
        .await
        .expect("Timed out waiting for NuGet debug run to finish")
        .unwrap()
        .unwrap();
    assert!(result.ok);
    while let Ok(event) = rx.try_recv() {
        match event {
            DebugEvent::Paused { line, source, .. } => {
                panic!(
                    "Unexpected pause after last line step over: line={line:?}, source={source:?}"
                );
            }
            DebugEvent::Kernel {
                event: KernelEvent { method, params },
            } if method == "dump" => {
                dumps.push(params["node"]["v"].clone());
            }
            _ => {}
        }
    }
    assert_eq!(dumps, vec![serde_json::json!(42)]);

    supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_async_await_and_lambda_stepping() {
    if skip_without_debug_adapter("csharp_debug_async_await_and_lambda_stepping") {
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("async_lambda.cs");
    let source = concat!(
        "var start = 5;\n",                                 // 1
        "await Task.Delay(10);\n",                          // 2 <- breakpoint
        "var computed = await ComputeAsync(start);\n",      // 3
        "var doubled = new[] { computed }.Select(n => {\n", // 4
        "    var result = n * 2;\n",                        // 5 <- breakpoint inside lambda
        "    return result;\n",                             // 6
        "}).First();\n",                                    // 7
        "doubled.Dump();\n",                                // 8
        "async Task<int> ComputeAsync(int n)\n",            // 9
        "{\n",                                              // 10
        "    await Task.Delay(10);\n",                      // 11
        "    return n + 3;\n",                              // 12
        "}\n",                                              // 13
    );
    std::fs::write(&script_path, source).unwrap();
    let script_path_str = script_path.to_string_lossy().into_owned();
    let expected_source = canonical_script_path(&script_path)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let supervisor = Arc::new(Supervisor::default());
    let (tx, mut rx) = mpsc::unbounded_channel::<DebugEvent>();
    let sup = Arc::clone(&supervisor);
    let path_clone = script_path_str.clone();
    let handle = tokio::spawn(async move {
        reported(sup.debug_language_at_with_data(
            "dbg-async",
            source,
            Language::Csharp,
            Some(&path_clone),
            &[2, 5],
            None,
            move |event| {
                let _ = tx.send(event);
            },
        ))
        .await
    });

    let mut dumps = Vec::new();
    let mut raw_stops = 0usize;

    let p1 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert_eq!(p1.line, Some(2));
    assert_eq!(p1.source.as_deref(), Some(expected_source.as_str()));
    assert_eq!(
        p1.frames
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        vec!["<top-level>"]
    );

    // Step Over `await Task.Delay(10);` -> lands on line 3.
    supervisor
        .debug_step_over("dbg-async", Some(p1.thread_id))
        .await
        .expect("step over await failed");
    let p2 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert_eq!(p2.line, Some(3));

    // Step Into `ComputeAsync(start)` -> lands inside `ComputeAsync` (lines 10-12).
    supervisor
        .debug_step_into("dbg-async", Some(p2.thread_id))
        .await
        .expect("step into ComputeAsync failed");
    let p3 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert!(
        matches!(p3.line, Some(10..=12)),
        "expected pause inside ComputeAsync (lines 10-12), got {:?}",
        p3.line
    );
    assert!(p3.frames.iter().all(|f| f.script));
    assert_eq!(p3.frames[0].name, "ComputeAsync()");

    // Continue to breakpoint inside the LINQ lambda on line 5 -> shows `<lambda>` then `<top-level>`.
    supervisor
        .debug_continue("dbg-async", Some(p3.thread_id))
        .await
        .expect("continue to lambda failed");
    let p4 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert_eq!(p4.line, Some(5));
    assert!(p4.frames.iter().all(|f| f.script));
    assert_eq!(p4.frames[0].name, "<lambda>");
    assert_eq!(p4.frames[1].name, "<top-level>");

    // Step Out of lambda (through Enumerable.Select/First external frames!) -> returns to `<top-level>`!
    supervisor
        .debug_step_out("dbg-async", Some(p4.thread_id))
        .await
        .expect("step out of lambda failed");
    let p5 = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
    assert_eq!(p5.source.as_deref(), Some(expected_source.as_str()));
    assert!(
        matches!(p5.line, Some(4 | 7 | 8)),
        "expected step out of lambda to return to top-level script (lines 4, 7, or 8), got {:?}",
        p5.line
    );
    assert!(p5.frames.iter().all(|f| f.script));
    assert_eq!(p5.frames[0].name, "<top-level>");

    // Continue and finish cleanly.
    supervisor
        .debug_continue("dbg-async", Some(p5.thread_id))
        .await
        .expect("continue failed");

    let result = timeout(Duration::from_secs(30), handle)
        .await
        .expect("Timed out waiting for async debug run to finish")
        .unwrap()
        .unwrap();
    assert!(result.ok);

    while let Ok(event) = rx.try_recv() {
        if let DebugEvent::Kernel {
            event: KernelEvent { method, params },
        } = event
        {
            if method == "dump" {
                dumps.push(params["node"]["v"].clone());
            }
        }
    }
    assert_eq!(dumps, vec![serde_json::json!(16)]);

    supervisor.shutdown().await;
}

const CONDITIONAL_LOOP: &str = concat!(
    "var count = 0;\n",
    "for (var i = 0; i < 100; i++)\n",
    "{\n",
    "    count++;\n",
    "}\n",
    "count.Dump();\n",
);

fn loop_breakpoint(condition: &str, revision: u64) -> DebugBreakpoint {
    DebugBreakpoint {
        line: 4,
        condition: Some(condition.into()),
        revision: Some(revision),
    }
}

async fn assert_loop_index(supervisor: &Supervisor, pause: &PausedSnapshot, expected: &str) {
    assert_eq!(pause.line, Some(4));
    assert_eq!(pause.reason, "breakpoint");
    let result = supervisor
        .debug_dap_request(
            "conditional-loop",
            "evaluate",
            Some(serde_json::json!({
                "expression": "i", "frameId": pause.frames[0].id, "context": "watch",
            })),
        )
        .await
        .unwrap();
    assert_eq!(result["result"], expected);
    println!(
        "conditional breakpoint paused with i = {}",
        result["result"]
    );
}

async fn check_conditional_loop(
    initial: &str,
    queued: bool,
    edited: Option<&str>,
    error: Option<&[&str]>,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("conditional.cs");
    std::fs::write(&path, CONDITIONAL_LOOP).unwrap();
    let path = path.to_str().unwrap();
    let supervisor = Supervisor::default();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let breakpoint = loop_breakpoint(initial, 1);
    let initial = if queued {
        &[][..]
    } else {
        std::slice::from_ref(&breakpoint)
    };
    let reservation = supervisor
        .reserve_debug_session_with_breakpoints("conditional-loop", Language::Csharp, initial, &[])
        .await
        .unwrap();
    if queued {
        supervisor
            .debug_set_breakpoints("conditional-loop", std::slice::from_ref(&breakpoint))
            .await
            .unwrap();
    }
    let run = reported(supervisor.debug_reserved_language_at_with_data(
        reservation,
        CONDITIONAL_LOOP,
        Some(path),
        None,
        move |event| {
            let _ = tx.send(event);
        },
    ));
    let check = async {
        let mut dumps = Vec::new();
        let mut raw_stops = 0;
        if error.is_none() {
            let pause = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
            assert_loop_index(
                &supervisor,
                &pause,
                if edited.is_some() { "20" } else { "50" },
            )
            .await;
            if let Some(edited) = edited {
                supervisor
                    .debug_set_breakpoints("conditional-loop", &[loop_breakpoint(edited, 2)])
                    .await
                    .unwrap();
            }
            supervisor
                .debug_continue("conditional-loop", Some(pause.thread_id))
                .await
                .unwrap();
            if edited.is_some() {
                let pause = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
                assert_loop_index(&supervisor, &pause, "80").await;
                supervisor
                    .debug_continue("conditional-loop", Some(pause.thread_id))
                    .await
                    .unwrap();
            }
        }

        let mut errors = Vec::new();
        let mut resume_notes = 0;
        while let Some(event) = rx.recv().await {
            match event {
                DebugEvent::Paused { line, reason, .. } => {
                    panic!("Unexpected pause at {line:?}: {reason}")
                }
                DebugEvent::Dap { event, .. } if event == "stopped" => raw_stops += 1,
                DebugEvent::BreakpointError {
                    breakpoint: failed,
                    message,
                } => {
                    assert_eq!(failed, breakpoint);
                    println!("breakpoint condition error: {message}");
                    errors.push(message);
                }
                DebugEvent::Kernel {
                    event: KernelEvent { method, params },
                } if method == "dump" => {
                    dumps.push(params["node"]["v"].clone());
                }
                DebugEvent::Kernel {
                    event: KernelEvent { method, params },
                } if method == "stream"
                    && params["stream"] == "stderr"
                    && params["text"]
                        == "Resumed after disabling a breakpoint with a condition error\n" =>
                {
                    resume_notes += 1;
                }
                _ => {}
            }
        }
        assert_eq!(dumps, [serde_json::json!(100)]);
        assert_eq!(raw_stops, if edited.is_some() { 2 } else { 1 });
        if let Some(expected) = error {
            assert_eq!(errors.len(), 1);
            assert_eq!(resume_notes, 1);
            assert!(
                expected.iter().any(|text| errors[0].contains(text)),
                "{}",
                errors[0]
            );
        } else {
            assert!(errors.is_empty(), "{errors:?}");
            assert_eq!(resume_notes, 0);
        }
    };

    let outcome = timeout(Duration::from_secs(50), async { tokio::join!(run, check) }).await;
    supervisor.shutdown().await;
    let (result, ()) = outcome.expect("Conditional breakpoint run timed out");
    assert!(result.unwrap().ok);
}

#[tokio::test]
async fn csharp_debug_continues_immediately_after_conditional_loop() {
    if skip_without_debug_adapter("csharp_debug_continues_immediately_after_conditional_loop")
        || !resolve_csharp_debug_adapter(None).unwrap().is_dncdbg()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("conditional.cs");
    let source = CONDITIONAL_LOOP.replace("i < 100", "i < 20_000");
    std::fs::write(&path, &source).unwrap();
    let supervisor = Supervisor::default();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let reservation = supervisor
        .reserve_debug_session_with_breakpoints(
            "conditional-loop",
            Language::Csharp,
            &[loop_breakpoint("i == 19_999", 1)],
            &[],
        )
        .await
        .unwrap();
    let run = reported(supervisor.debug_reserved_language_at_with_data(
        reservation,
        &source,
        path.to_str(),
        None,
        move |event| {
            let _ = tx.send(event);
        },
    ));
    // The debugger exchanges tens of thousands of messages in this test.
    // Leave room for the other integration tests to compile scripts in parallel.
    let check = async {
        let start = std::time::Instant::now();
        let mut dumps = Vec::new();
        let mut stops = 0;
        let pause = wait_for_pause(&mut rx, &mut dumps, &mut stops, Duration::from_secs(300)).await;
        let elapsed = start.elapsed();
        assert_eq!(pause.line, Some(4));
        assert_eq!(pause.reason, "breakpoint");
        // Send Continue as the first command after the pause is published.
        let continued = supervisor
            .debug_continue("conditional-loop", Some(pause.thread_id))
            .await;
        println!("20,000 conditional hits in {elapsed:.3?}, continue: {continued:?}");
        continued.unwrap();
        while let Some(event) = rx.recv().await {
            match event {
                DebugEvent::Paused { .. } | DebugEvent::BreakpointError { .. } => {
                    panic!("Unexpected event after Continue: {event:?}");
                }
                DebugEvent::Kernel {
                    event: KernelEvent { method, params },
                } if method == "dump" => {
                    dumps.push(params["node"]["v"].clone());
                }
                _ => {}
            }
        }
        assert_eq!(dumps, [serde_json::json!(20_000)]);
        assert_eq!(stops, 1);
    };
    let outcome = timeout(Duration::from_secs(320), async { tokio::join!(run, check) }).await;
    supervisor.shutdown().await;
    let (result, ()) = outcome.expect("Conditional breakpoint run timed out");
    assert!(result.unwrap().ok);
}

// Every iteration retires a thread right before the breakpoint: `IsAlive` turns
// false while the debugger may not have heard of the exit yet. dncdbg 1.4.x
// fails a resume in that window with CORDBG_E_BAD_THREAD_STATE (0x8013132d).
const THREAD_CHURN: &str = concat!(
    "var count = 0;\n",
    "for (var i = 0; i < 60; i++)\n",
    "{\n",
    "    var t = new System.Threading.Thread(() => {}); t.Start(); while (t.IsAlive) { }\n",
    "    count++;\n",
    "}\n",
    "count.Dump();\n",
);

#[tokio::test]
async fn csharp_debug_resumes_after_threads_exit() {
    if skip_without_debug_adapter("csharp_debug_resumes_after_threads_exit") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("churn.cs");
    std::fs::write(&path, THREAD_CHURN).unwrap();
    let supervisor = Supervisor::default();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let reservation = supervisor
        .reserve_debug_session_with_breakpoints(
            "thread-churn",
            Language::Csharp,
            &[DebugBreakpoint::from(5)],
            &[],
        )
        .await
        .unwrap();
    let run = reported(supervisor.debug_reserved_language_at_with_data(
        reservation,
        THREAD_CHURN,
        path.to_str(),
        None,
        move |event| {
            let _ = tx.send(event);
        },
    ));
    let check = async {
        let mut dumps = Vec::new();
        let mut stops = 0;
        let mut pause = next_pause(&mut rx, &mut dumps, &mut stops).await;
        for iteration in 0..60 {
            assert_eq!(pause.line, Some(5), "iteration {iteration}");
            // Step over every other pause: a step resumes the threads too.
            if iteration % 2 == 1 {
                supervisor
                    .debug_step_over("thread-churn", Some(pause.thread_id))
                    .await
                    .unwrap_or_else(|error| panic!("step {iteration}: {error}"));
                pause = next_pause(&mut rx, &mut dumps, &mut stops).await;
                assert_eq!(pause.reason, "step", "iteration {iteration}");
            }
            supervisor
                .debug_continue("thread-churn", Some(pause.thread_id))
                .await
                .unwrap_or_else(|error| panic!("continue {iteration}: {error}"));
            if iteration < 59 {
                pause = next_pause(&mut rx, &mut dumps, &mut stops).await;
            }
        }
        while let Some(event) = rx.recv().await {
            match event {
                DebugEvent::Paused { .. } => panic!("Unexpected pause: {event:?}"),
                DebugEvent::Kernel {
                    event: KernelEvent { method, params },
                } if method == "dump" => dumps.push(params["node"]["v"].clone()),
                _ => {}
            }
        }
        assert_eq!(dumps, [serde_json::json!(60)]);
    };
    let outcome = timeout(Duration::from_secs(120), async { tokio::join!(run, check) }).await;
    supervisor.shutdown().await;
    let (result, ()) = outcome.expect("Thread churn run timed out");
    assert!(result.unwrap().ok);
}

#[tokio::test]
async fn csharp_debug_skips_false_conditions_while_threads_exit() {
    if skip_without_debug_adapter("csharp_debug_skips_false_conditions_while_threads_exit") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("churn.cs");
    std::fs::write(&path, THREAD_CHURN).unwrap();
    let supervisor = Supervisor::default();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let reservation = supervisor
        .reserve_debug_session_with_breakpoints(
            "thread-churn",
            Language::Csharp,
            &[DebugBreakpoint {
                line: 5,
                condition: Some("i == 59".into()),
                revision: Some(1),
            }],
            &[],
        )
        .await
        .unwrap();
    let run = reported(supervisor.debug_reserved_language_at_with_data(
        reservation,
        THREAD_CHURN,
        path.to_str(),
        None,
        move |event| {
            let _ = tx.send(event);
        },
    ));
    let check = async {
        let mut dumps = Vec::new();
        let mut stops = 0;
        let pause = next_pause(&mut rx, &mut dumps, &mut stops).await;
        let index = supervisor
            .debug_dap_request(
                "thread-churn",
                "evaluate",
                Some(serde_json::json!({
                    "expression": "i", "frameId": pause.frames[0].id, "context": "watch",
                })),
            )
            .await
            .unwrap();
        assert_eq!(
            index["result"], "59",
            "paused while the condition was false"
        );
        // The extra evaluate above runs the debuggee, so this resume is safe
        // either way. The host's resumes before it are what this test covers.
        supervisor
            .debug_continue("thread-churn", Some(pause.thread_id))
            .await
            .unwrap();
        while let Some(event) = rx.recv().await {
            match event {
                DebugEvent::Paused { .. } => panic!("Unexpected pause: {event:?}"),
                DebugEvent::Kernel {
                    event: KernelEvent { method, params },
                } if method == "dump" => dumps.push(params["node"]["v"].clone()),
                _ => {}
            }
        }
        assert_eq!(dumps, [serde_json::json!(60)]);
    };
    let outcome = timeout(Duration::from_secs(120), async { tokio::join!(run, check) }).await;
    supervisor.shutdown().await;
    let (result, ()) = outcome.expect("Thread churn run timed out");
    assert!(result.unwrap().ok);
}

#[tokio::test]
async fn csharp_debug_queued_condition_stops_only_at_iteration_fifty() {
    if skip_without_debug_adapter("csharp_debug_queued_condition_stops_only_at_iteration_fifty") {
        return;
    }
    check_conditional_loop("i == 50", true, None, None).await;
}

#[tokio::test]
async fn csharp_debug_condition_can_change_while_paused() {
    if skip_without_debug_adapter("csharp_debug_condition_can_change_while_paused") {
        return;
    }
    check_conditional_loop("i == 20", false, Some("i == 80"), None).await;
}

#[tokio::test]
async fn csharp_debug_reports_invalid_conditions_once_and_resumes() {
    if skip_without_debug_adapter("csharp_debug_reports_invalid_conditions_once_and_resumes") {
        return;
    }
    let unknown = if resolve_csharp_debug_adapter(None).unwrap().is_dncdbg() {
        "A name in the breakpoint condition could not be resolved."
    } else {
        "does not exist in the current context"
    };
    for (condition, error) in [
        (
            "i ==",
            &["Expected expression", "malformed or incomplete syntax"][..],
        ),
        ("missingName", &[unknown][..]),
        ("i", &["must evaluate to a boolean"][..]),
        ("x => x == 1", &["not implemented"][..]),
    ] {
        check_conditional_loop(condition, false, None, Some(error)).await;
    }
}

#[tokio::test]
async fn csharp_debug_preserves_valid_condition_on_the_failed_breakpoints_line() {
    if skip_without_debug_adapter(
        "csharp_debug_preserves_valid_condition_on_the_failed_breakpoints_line",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("conditional.cs");
    std::fs::write(&path, CONDITIONAL_LOOP).unwrap();
    let supervisor = Supervisor::default();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let invalid = loop_breakpoint("missingName", 1);
    let reservation = supervisor
        .reserve_debug_session_with_breakpoints(
            "conditional-loop",
            Language::Csharp,
            &[invalid.clone(), loop_breakpoint("i == 50", 2)],
            &[],
        )
        .await
        .unwrap();
    let run = reported(supervisor.debug_reserved_language_at_with_data(
        reservation,
        CONDITIONAL_LOOP,
        path.to_str(),
        None,
        move |event| {
            let _ = tx.send(event);
        },
    ));
    let check = async {
        loop {
            if let DebugEvent::BreakpointError { breakpoint, .. } = rx.recv().await.unwrap() {
                assert_eq!(breakpoint, invalid);
                break;
            }
        }
        let mut dumps = Vec::new();
        let mut raw_stops = 0;
        // netcoredbg's native condition failure reports its own initial stop.
        let expected = if resolve_csharp_debug_adapter(None).unwrap().is_dncdbg() {
            &["50"][..]
        } else {
            &["0", "50"][..]
        };
        for expected in expected {
            let pause = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
            assert_loop_index(&supervisor, &pause, expected).await;
            supervisor
                .debug_continue("conditional-loop", Some(pause.thread_id))
                .await
                .unwrap();
        }
        while let Some(event) = rx.recv().await {
            assert!(!matches!(
                event,
                DebugEvent::Paused { .. } | DebugEvent::BreakpointError { .. }
            ));
        }
    };
    let outcome = timeout(Duration::from_secs(50), async { tokio::join!(run, check) }).await;
    supervisor.shutdown().await;
    let (result, ()) = outcome.expect("Same-line conditional breakpoint run timed out");
    assert!(result.unwrap().ok);
}

#[tokio::test]
async fn csharp_debug_inspects_script_frames_and_pages_large_lists() {
    if skip_without_debug_adapter("csharp_debug_inspects_script_frames_and_pages_large_lists") {
        return;
    }

    const SCRIPT_ID: &str = "dbg-variables";
    const SOURCE: &str = r#"
Outer().Dump();

static int Outer()
{
    var outerValue = 41;
    return Inner() + outerValue;

    static int Inner()
    {
        var value = 7;
        var message = "hello";
        var nested = new OuterObject { Inner = new InnerObject { Items = new() { 2, 4, 6 } } };
        var big = System.Linq.Enumerable.Range(0, 100_000).ToList();
        value += 5;
        value *= 2;
        return value + message.Length + nested.Inner.Items.Count + big.Count;
    }
}

class OuterObject { public InnerObject Inner = new(); }
class InnerObject { public System.Collections.Generic.List<int> Items = new(); }
"#;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("variables.cs");
    std::fs::write(&path, SOURCE).unwrap();
    let line = |text: &str| SOURCE.lines().position(|line| line.trim() == text).unwrap() as u32 + 1;
    let first_line = line("value += 5;");
    let step_line = line("value *= 2;");
    let last_line = line("return value + message.Length + nested.Inner.Items.Count + big.Count;");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let supervisor = Arc::new(Supervisor::default());
    let run_sup = Arc::clone(&supervisor);
    let run = tokio::spawn(async move {
        reported(run_sup.debug_language_at_with_data(
            SCRIPT_ID,
            SOURCE,
            Language::Csharp,
            path.to_str(),
            &[first_line, last_line],
            None,
            move |event| {
                let _ = tx.send(event);
            },
        ))
        .await
    });

    fn named<'a>(rows: &'a [serde_json::Value], name: &str) -> &'a serde_json::Value {
        rows.iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("No variable {name} in {rows:?}"))
    }

    async fn children(
        sup: &Supervisor,
        generation: u64,
        parent: &serde_json::Value,
        start: u32,
        count: u32,
    ) -> Vec<serde_json::Value> {
        sup.debug_variables(
            SCRIPT_ID,
            generation,
            parent["variablesReference"].as_i64().unwrap(),
            start,
            count,
        )
        .await
        .unwrap()
    }

    async fn locals(
        sup: &Supervisor,
        pause: &PausedSnapshot,
        frame: usize,
    ) -> Vec<serde_json::Value> {
        let scopes = sup
            .debug_scopes(SCRIPT_ID, pause.generation, pause.frames[frame].id)
            .await
            .unwrap();
        children(sup, pause.generation, named(&scopes, "Locals"), 0, 100).await
    }

    let inspection_sup = Arc::clone(&supervisor);
    let inspection = tokio::spawn(async move {
        let sup = &inspection_sup;
        let mut dumps = Vec::new();
        let mut raw_stops = 0;
        let paused = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
        assert_eq!(paused.line, Some(first_line));
        let generation = paused.generation;
        let current = locals(sup, &paused, 0).await;
        assert_eq!(named(&current, "value")["value"], "7");
        assert_eq!(named(&current, "message")["value"], "\"hello\"");

        let nested = children(sup, generation, named(&current, "nested"), 0, 100).await;
        let inner = children(sup, generation, named(&nested, "Inner"), 0, 100).await;
        assert!(
            named(&inner, "Items")["variablesReference"]
                .as_i64()
                .unwrap()
                > 0
        );

        let list = named(&current, "big");
        let fields = children(sup, generation, list, 0, 100).await;
        let (backing, first, next_offset) =
            if let Some(backing) = fields.iter().find(|row| row["name"] == "_items") {
                assert_eq!(named(&fields, "_size")["value"], "100000");
                assert_eq!(backing["namedVariables"], 100_000);
                (
                    backing.clone(),
                    children(sup, generation, backing, 0, 100).await,
                    99_900,
                )
            } else {
                assert_eq!(list["indexedVariables"], 100_000);
                (list.clone(), fields, 100)
            };
        let next = children(sup, generation, &backing, next_offset, 100).await;
        assert_eq!(first.len(), 100);
        assert_eq!(first[0]["name"], "[0]");
        assert_eq!(first[99]["value"], "99");
        assert_eq!(next.len(), 100);
        assert_eq!(next[0]["name"], format!("[{next_offset}]"));
        assert_eq!(next[99]["value"], (next_offset + 99).to_string());
        if next_offset == 100 {
            let start = std::time::Instant::now();
            let last = children(sup, generation, &backing, 99_900, 100).await;
            println!("Last page of 100,000-item list in {:.3?}", start.elapsed());
            assert_eq!(last.len(), 100);
            for (offset, row) in last.iter().enumerate() {
                let index = 99_900 + offset;
                assert_eq!(row["name"], format!("[{index}]"));
                assert_eq!(row["value"], index.to_string());
            }
        }
        assert!(sup
            .debug_variables(
                SCRIPT_ID,
                generation,
                backing["variablesReference"].as_i64().unwrap(),
                0,
                100_000
            )
            .await
            .is_err());

        assert_eq!(
            named(&locals(sup, &paused, 1).await, "outerValue")["value"],
            "41"
        );
        let external = paused
            .all_frames
            .iter()
            .find(|frame| !frame.script)
            .unwrap();
        assert!(sup
            .debug_scopes(SCRIPT_ID, generation, external.id)
            .await
            .is_err());

        sup.debug_step_over(SCRIPT_ID, Some(paused.thread_id))
            .await
            .unwrap();
        let stepped = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
        assert_eq!(stepped.line, Some(step_line));
        assert_ne!(stepped.generation, generation);
        assert!(sup
            .debug_scopes(SCRIPT_ID, generation, paused.frames[0].id)
            .await
            .is_err());
        assert!(sup
            .debug_variables(
                SCRIPT_ID,
                generation,
                backing["variablesReference"].as_i64().unwrap(),
                0,
                100
            )
            .await
            .is_err());
        assert_eq!(
            named(&locals(sup, &stepped, 0).await, "value")["value"],
            "12"
        );

        sup.debug_continue(SCRIPT_ID, Some(stepped.thread_id))
            .await
            .unwrap();
        let continued = next_pause(&mut rx, &mut dumps, &mut raw_stops).await;
        assert_eq!(continued.line, Some(last_line));
        assert_eq!(
            named(&locals(sup, &continued, 0).await, "value")["value"],
            "24"
        );
        sup.debug_continue(SCRIPT_ID, Some(continued.thread_id))
            .await
            .unwrap();
        assert!(
            timeout(Duration::from_secs(30), run)
                .await
                .unwrap()
                .unwrap()
                .unwrap()
                .ok
        );
    });

    let result = inspection.await;
    supervisor.shutdown().await;
    result.unwrap();
}

/// A script paused under the debugger, for the hover and Evaluate tests.
struct Evaluating {
    supervisor: Arc<Supervisor>,
    events: mpsc::UnboundedReceiver<DebugEvent>,
    run: tokio::task::JoinHandle<Result<codingpad_kernel_core::RunResult, String>>,
    dumps: Vec<serde_json::Value>,
    stops: usize,
    id: &'static str,
    pause: PausedSnapshot,
    _dir: tempfile::TempDir,
}

/// Pause `source` at the first line that trims to each of `breakpoints`.
async fn pause_script(id: &'static str, source: &'static str, breakpoints: &[&str]) -> Evaluating {
    pause_script_in(tempfile::tempdir().unwrap(), id, source, breakpoints).await
}

async fn pause_script_in(
    dir: tempfile::TempDir,
    id: &'static str,
    source: &'static str,
    breakpoints: &[&str],
) -> Evaluating {
    pause_script_with(dir, id, source, breakpoints, &[], false).await
}

/// `pause_script_in`, breaking on exceptions too. If `queued`, they are chosen
/// while the run is being prepared, not when it is asked for.
async fn pause_script_with(
    dir: tempfile::TempDir,
    id: &'static str,
    source: &'static str,
    breakpoints: &[&str],
    exceptions: &[&str],
    queued: bool,
) -> Evaluating {
    let path = dir.path().join("evaluate.cs");
    std::fs::write(&path, source).unwrap();
    let lines: Vec<DebugBreakpoint> = breakpoints
        .iter()
        .map(|text| {
            source
                .lines()
                .position(|line| line.trim() == *text)
                .unwrap() as u32
                + 1
        })
        .map(DebugBreakpoint::from)
        .collect();
    let exceptions: Vec<String> = exceptions.iter().map(ToString::to_string).collect();
    let (tx, mut events) = mpsc::unbounded_channel();
    let supervisor = Arc::new(Supervisor::default());
    let run_supervisor = Arc::clone(&supervisor);
    let reservation = supervisor
        .reserve_debug_session_with_breakpoints(
            id,
            Language::Csharp,
            &lines,
            if queued { &[] } else { &exceptions },
        )
        .await
        .unwrap();
    if queued {
        supervisor
            .debug_set_exception_breakpoints(id, &exceptions)
            .await
            .unwrap();
    }
    let run = tokio::spawn(async move {
        reported(run_supervisor.debug_reserved_language_at_with_data(
            reservation,
            source,
            path.to_str(),
            None,
            move |event| {
                let _ = tx.send(event);
            },
        ))
        .await
    });
    let mut dumps = Vec::new();
    let mut stops = 0;
    let pause = next_pause(&mut events, &mut dumps, &mut stops).await;
    Evaluating {
        supervisor,
        events,
        run,
        dumps,
        stops,
        id,
        pause,
        _dir: dir,
    }
}

impl Evaluating {
    async fn read_locals(&self) -> Vec<serde_json::Value> {
        let scopes = self
            .supervisor
            .debug_scopes(self.id, self.pause.generation, self.pause.frames[0].id)
            .await
            .unwrap();
        let locals = scopes
            .iter()
            .find(|scope| scope["name"] == "Locals")
            .unwrap();
        self.variables(&locals["variablesReference"]).await
    }

    async fn send(&self, expression: &str, hover: bool) -> serde_json::Value {
        let started = std::time::Instant::now();
        let result = self
            .supervisor
            .debug_evaluate(
                self.id,
                self.pause.generation,
                self.pause.frames[0].id,
                expression,
                hover,
            )
            .await
            .unwrap_or_else(|error| panic!("{expression}: {error}"));
        println!(
            "{} {expression:?} [{:?}] -> {}",
            if hover { "hover" } else { "evaluate" },
            started.elapsed(),
            result.to_string().chars().take(220).collect::<String>()
        );
        result
    }

    async fn evaluate(&self, expression: &str) -> serde_json::Value {
        self.send(expression, false).await
    }

    async fn hover(&self, expression: &str) -> serde_json::Value {
        self.send(expression, true).await
    }

    /// The value of an expression that evaluates to a scalar.
    async fn value(&self, expression: &str) -> serde_json::Value {
        let result = self.evaluate(expression).await;
        assert_eq!(result["kind"], "dump", "{expression}: {result}");
        result["node"]["v"].clone()
    }

    /// Wait for the script's standard output to contain `text`.
    async fn output(&mut self, text: &str) {
        let mut seen = String::new();
        timeout(Duration::from_secs(10), async {
            while !seen.contains(text) {
                if let Some(DebugEvent::Kernel {
                    event: KernelEvent { method, params },
                }) = self.events.recv().await
                {
                    if method == "stream" && params["stream"] == "stdout" {
                        seen.push_str(params["text"].as_str().unwrap_or_default());
                    }
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {text:?} in the output: {seen:?}"));
    }

    /// The next `stream` or `dump` event whose params contain `text`.
    async fn written(&mut self, text: &str) -> serde_json::Value {
        timeout(Duration::from_secs(10), async {
            while let Some(event) = self.events.recv().await {
                if let DebugEvent::Kernel {
                    event: KernelEvent { method, params },
                } = event
                {
                    if (method == "stream" || method == "dump") && params.to_string().contains(text)
                    {
                        return params;
                    }
                }
            }
            panic!("Debug event channel closed before {text:?} was written");
        })
        .await
        .unwrap_or_else(|_| panic!("no {text:?} was written"))
    }

    async fn error(&self, expression: &str) -> String {
        let result = self.evaluate(expression).await;
        assert_eq!(result["kind"], "error", "{expression}: {result}");
        result["message"].as_str().unwrap().to_owned()
    }

    async fn variables(&self, reference: &serde_json::Value) -> Vec<serde_json::Value> {
        self.supervisor
            .debug_variables(
                self.id,
                self.pause.generation,
                reference.as_i64().unwrap(),
                0,
                100,
            )
            .await
            .unwrap()
    }

    /// A raw adapter request in the top frame, around the app's routing.
    async fn raw(&self, command: &str, mut arguments: serde_json::Value) -> serde_json::Value {
        arguments["frameId"] = self.pause.frames[0].id.into();
        self.supervisor
            .debug_dap_request(self.id, command, Some(arguments))
            .await
            .unwrap_or_else(|error| panic!("{command}: {error}"))
    }

    /// Choose the exceptions to break on from now on.
    async fn break_on(&self, exceptions: &[&str]) {
        let filters: Vec<String> = exceptions.iter().map(ToString::to_string).collect();
        self.supervisor
            .debug_set_exception_breakpoints(self.id, &filters)
            .await
            .unwrap();
    }

    fn assert_paused_on(&self, line: u32, id: &str, description: &str) {
        assert_eq!(self.pause.line, Some(line));
        assert_eq!(self.pause.reason, "exception");
        let exception = self.pause.exception.as_ref().expect("no exception");
        assert_eq!(
            (exception.id.as_str(), exception.description.as_str()),
            (id, description)
        );
    }

    async fn step_over(&mut self) {
        self.supervisor
            .debug_step_over(self.id, Some(self.pause.thread_id))
            .await
            .unwrap();
        self.pause = next_pause(&mut self.events, &mut self.dumps, &mut self.stops).await;
    }

    async fn resume(&mut self) {
        self.supervisor
            .debug_continue(self.id, Some(self.pause.thread_id))
            .await
            .unwrap();
        self.pause = next_pause(&mut self.events, &mut self.dumps, &mut self.stops).await;
    }

    /// Wait for the run to end; returns its result and stderr text.
    async fn finish(mut self) -> (codingpad_kernel_core::RunResult, String) {
        let result = timeout(Duration::from_secs(30), self.run)
            .await
            .expect("Timed out waiting for the debug run to end")
            .unwrap()
            .unwrap();
        let mut errors = String::new();
        while let Ok(event) = self.events.try_recv() {
            if let DebugEvent::Kernel {
                event: KernelEvent { method, params },
            } = event
            {
                if method == "stream" && params["stream"] == "stderr" {
                    errors.push_str(params["text"].as_str().unwrap_or_default());
                }
            }
        }
        self.supervisor.shutdown().await;
        (result, errors)
    }
}

#[tokio::test]
async fn csharp_debug_uses_collection_proxy_views_when_available() {
    if skip_without_debug_adapter("csharp_debug_uses_collection_proxy_views_when_available") {
        return;
    }
    const SOURCE: &str = r#"
var map = new Dictionary<string, int> { ["answer"] = 42 };
var set = new HashSet<int> { 7, 11 };
Console.WriteLine(map.Count + set.Count);
"#;
    let script = pause_script(
        "dbg-collection-proxies",
        SOURCE,
        &["Console.WriteLine(map.Count + set.Count);"],
    )
    .await;
    script.read_locals().await;
    let map = script.hover("map").await;
    let set = script.hover("set").await;
    let map_rows = script.variables(&map["variablesReference"]).await;
    let set_rows = script.variables(&set["variablesReference"]).await;
    if resolve_csharp_debug_adapter(None).unwrap().is_dncdbg() {
        assert_eq!(map["indexedVariables"], 1);
        assert!(
            map_rows
                .iter()
                .any(|row| row["name"] == "[0]" && row["value"] == "42"),
            "{map_rows:?}"
        );
        assert_eq!(set["indexedVariables"], 2);
        assert_eq!(set_rows[0]["name"], "[0]");
        assert_eq!(set_rows[0]["value"], "7");
        assert_eq!(set_rows[1]["value"], "11");
    } else {
        assert!(map_rows.iter().any(|row| row["name"] == "_entries"));
        assert!(set_rows.iter().any(|row| row["name"] == "_entries"));
    }
    script.supervisor.shutdown().await;
}

async fn list_items(
    script: &Evaluating,
    list: &serde_json::Value,
    size: u32,
) -> Vec<serde_json::Value> {
    let rows = script.variables(&list["variablesReference"]).await;
    if let Some(items) = rows.iter().find(|row| row["name"] == "_items") {
        assert!(rows.iter().any(|row| row["name"] == "_size"
            && row["value"].as_str().and_then(|value| value.parse().ok()) == Some(size)));
        script.variables(&items["variablesReference"]).await
    } else {
        assert_eq!(list["indexedVariables"], size);
        rows
    }
}

#[tokio::test]
async fn csharp_debug_hovers_and_evaluates_in_the_paused_frame() {
    if skip_without_debug_adapter("csharp_debug_hovers_and_evaluates_in_the_paused_frame") {
        return;
    }

    const SOURCE: &str = r#"
#:package CodingPad.Test.EvalPkg@1.0.0
using System.Collections.Generic;
using System.Text;
using EvalPkg;
var people = new List<Person> { new("Ada", 36), new("Bo", 12), new("Cy", 51) };
var names = new List<string> { "a", "b" };
var builder = new StringBuilder("sb");
var entry = new KeyValuePair<string, object>("k", 1);
var anons = people.Select(p => new { p.Name }).ToList();
var threshold = 30;
var when = new DateTime(2026, 1, 2);
int? maybe = 4;
var pair = (1, "one");
string nothing = null;
var anonymous = new { Total = 3 };
Console.WriteLine(threshold);
new Counter().Run(people);

record Person(string Name, int Age);

class Counter
{
    private int hidden = 10;

    public void Run(List<Person> list)
    {
        var local = list.Count;
        Console.WriteLine(local + hidden);
    }
}
"#;

    let dir = tempfile::tempdir().unwrap();
    local_package(
        dir.path(),
        "CodingPad.Test.EvalPkg",
        "namespace EvalPkg;\npublic static class Greeter\n{\n    public static string Greet(string name) => \"hi \" + name;\n    public static int Twice(this int number) => number * 2;\n}\n",
    );
    let mut script = pause_script_in(
        dir,
        "dbg-evaluate",
        SOURCE,
        &[
            "Console.WriteLine(threshold);",
            "Console.WriteLine(local + hidden);",
        ],
    )
    .await;

    script.read_locals().await;
    // Hovering `people` returns its items.
    let people = script.hover("people").await;
    assert_eq!(people["kind"], "value");
    assert_eq!(people["type"], "System.Collections.Generic.List<Person>");
    let items = list_items(&script, &people, 3).await;
    let first = script.variables(&items[0]["variablesReference"]).await;
    assert!(first
        .iter()
        .any(|row| row["name"] == "Name" && row["value"] == "\"Ada\""));
    // Hover only reads locals.
    assert!(script.hover("people.Count").await.is_null());
    assert!(script.hover("Math.PI").await.is_null());
    assert_eq!(script.hover("threshold").await["value"], "30");
    assert_eq!(script.hover("@nothing").await["value"], "null");

    // The script's implicit and own `using`s, without qualification.
    assert_eq!(script.value("Math.Abs(-1)").await, 1);
    let now = script.evaluate("DateTime.Now").await;
    assert_eq!(now["node"]["type"], "System.DateTime", "{now}");
    let written = script.evaluate("Console.WriteLine(\"x\")").await;
    assert_eq!(written["kind"], "message", "{written}");
    assert_eq!(written["message"], "(no value)");
    script.output("x").await;
    assert_eq!(script.value("int.Parse(\"4\")").await, 4);
    assert_eq!(script.value("string.Join(\",\", names)").await, "a,b");
    assert_eq!(
        script
            .value("new StringBuilder(\"q\").Append(builder).ToString()")
            .await,
        "qsb"
    );
    // Its `#:package` references.
    assert_eq!(script.value("Greeter.Greet(\"Ada\")").await, "hi Ada");
    assert_eq!(script.value("threshold.Twice()").await, 60);
    // CodingPad's script globals.
    assert_eq!(script.value("Cancel.IsCancellationRequested").await, false);
    assert_eq!(script.value("Cache(\"five\", () => 5)").await, 5);

    // Lambdas and LINQ, against the script's own types.
    assert_eq!(script.value("people.Count(p => p.Age > 30)").await, 2);
    assert_eq!(
        script.value("people.Count(p => p.Age > threshold)").await,
        2
    );
    let older = script
        .evaluate("people.Where(p => p.Age > 30).Select(p => p.Name)")
        .await;
    assert_eq!(older["kind"], "dump", "{older}");
    let text = older["node"].to_string();
    assert!(text.contains("Ada") && text.contains("Cy") && !text.contains("Bo"));
    assert_eq!(
        script
            .value("new[] { when.Year, maybe.Value, pair.Item1, anonymous.Total }.Sum(x => x)")
            .await,
        2026 + 4 + 1 + 3
    );
    assert_eq!(script.value("nothing ?? \"none\"").await, "none");
    // Locals whose types netcoredbg or C# cannot spell as they are.
    assert_eq!(script.value("entry.Value").await, 1);
    assert_eq!(script.value("anons.Count").await, 3);
    assert_eq!(script.value("anons[0].Name").await, "Ada");

    // A large result is one bounded page that pages through the same helper.
    let many = script
        .evaluate("Enumerable.Range(0, 100000).Select(i => new { i, text = new string('x', 40) })")
        .await;
    assert_eq!(many["kind"], "dump", "{many}");
    assert_eq!(many["node"]["rows"].as_array().unwrap().len(), 100);
    let page = script
        .supervisor
        .debug_evaluate_expand(
            script.id,
            script.pause.generation,
            script.pause.frames[0].id,
            many["node"]["handle"].as_str().unwrap(),
            many["node"]["next"].as_str(),
            100,
        )
        .await
        .unwrap();
    assert_eq!(page["kind"], "dump", "{page}");
    assert!(page["node"].to_string().contains("150"));

    // Errors are messages; the session carries on.
    assert!(script.error("nope").await.contains("nope"));
    assert!(script
        .error("people.Cont")
        .await
        .contains("does not contain a definition for 'Cont'"));
    assert!(script.error("threshold +").await.contains("CS1733"));
    for expression in ["threshold = 1", "int.TryParse(\"5\", out threshold)"] {
        let message = script.error(expression).await;
        assert!(message.contains("'threshold'"), "{message}");
    }
    for (expression, exception) in [
        ("people.First(p => p.Age > 99)", "InvalidOperationException"),
        ("int.Parse(\"x\")", "FormatException"),
        ("people[9]", "ArgumentOutOfRangeException"),
    ] {
        let message = script.error(expression).await;
        assert!(message.starts_with(exception), "{message}");
    }
    let printed = script
        .evaluate("people.ForEach(p => Console.WriteLine(p.Name))")
        .await;
    assert_eq!(printed["kind"], "message", "{printed}");
    script.output("Cy").await;

    // Stepping works afterwards, and nothing of the helper is on the stack.
    let before = script.pause.generation;
    let frame = script.pause.frames[0].id;
    script.step_over().await;
    assert!(script
        .pause
        .all_frames
        .iter()
        .all(|frame| !frame.name.contains("CodingPadExpression")
            && !frame.name.contains("DebugEval")));
    assert!(
        script
            .supervisor
            .debug_evaluate(script.id, before, frame, "threshold", false)
            .await
            .is_err(),
        "an earlier pause cannot be evaluated"
    );

    // A method frame: its locals, `this`, and private members written bare.
    script.resume().await;
    assert_eq!(script.value("local + hidden").await, 13);
    assert_eq!(
        script
            .value("list.Where(p => p.Age > hidden).Count() + this.hidden")
            .await,
        13
    );

    script
        .supervisor
        .debug_continue(script.id, None)
        .await
        .unwrap();
    let (result, errors) = script.finish().await;
    assert!(result.ok, "{errors}");
}

#[tokio::test]
async fn csharp_debug_hover_runs_no_code() {
    if skip_without_debug_adapter("csharp_debug_hover_runs_no_code") {
        return;
    }

    const SOURCE: &str = r#"
using System.Collections.Generic;
var c = new Counter();
var people = new List<Counter> { c };
c.Run();

class Counter
{
    public int Calls;
    public int Bump => ++Calls;
    public override string ToString() => (++Calls).ToString();

    public void Run()
    {
        var here = 1;
        Console.WriteLine(here);
    }
}
"#;

    let mut script = pause_script(
        "dbg-hover",
        SOURCE,
        &["c.Run();", "Console.WriteLine(here);"],
    )
    .await;

    script.read_locals().await;
    for expression in ["c.Bump", "people[0].Bump", "c.Bump + 1", "Bump"] {
        assert!(script.hover(expression).await.is_null(), "{expression}");
    }
    assert_eq!(script.hover("c").await["type"], "Counter");
    // What the popover reads to show a list's items at once runs nothing of the
    // script's.
    let people = script.hover("people").await;
    assert_eq!(list_items(&script, &people, 1).await[0]["name"], "[0]");
    assert_eq!(script.value("c.Calls").await, 0);

    // In a method: `this` and locals have values, its members do not.
    script.resume().await;
    script.read_locals().await;
    for expression in ["Bump", "Calls", "this.Bump"] {
        assert!(script.hover(expression).await.is_null(), "{expression}");
    }
    assert_eq!(script.hover("this").await["type"], "Counter");
    assert_eq!(script.hover("here").await["value"], "1");
    assert_eq!(script.value("this.Calls").await, 0);

    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_hover_reuses_the_pause_locals_with_debugger_display() {
    if skip_without_debug_adapter(
        "csharp_debug_hover_reuses_the_pause_locals_with_debugger_display",
    ) || !resolve_csharp_debug_adapter(None).unwrap().is_dncdbg()
    {
        return;
    }
    const SOURCE: &str = r#"
using System.Diagnostics;
var display = new Display();
Console.WriteLine(display.Calls);
[DebuggerDisplay("{Bump()}")]
class Display
{
    public int Calls;
    public int Bump() => ++Calls;
}
"#;
    let script = pause_script(
        "dbg-display",
        SOURCE,
        &["Console.WriteLine(display.Calls);"],
    )
    .await;
    // Hovering before Variables has loaded leaves the debuggee untouched.
    assert!(script.hover("display").await.is_null());
    let rows = script.read_locals().await;
    let display = rows.iter().find(|row| row["name"] == "display").unwrap();
    assert_eq!(display["value"], "1");
    for _ in 0..2 {
        assert_eq!(script.hover("display").await["value"], "1");
        assert_eq!(script.read_locals().await, rows);
    }
    assert_eq!(script.value("display.Calls").await, 1);
    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_hover_shows_what_an_evaluation_changed() {
    if skip_without_debug_adapter("csharp_debug_hover_shows_what_an_evaluation_changed")
        || !resolve_csharp_debug_adapter(None).unwrap().is_dncdbg()
    {
        return;
    }
    const SOURCE: &str = r#"
using System.Diagnostics;
var box = new Box();
Console.WriteLine(box.Value);
[DebuggerDisplay("Value = {Value}")]
class Box { public int Value = 1; }
"#;
    let script = pause_script(
        "dbg-stale-locals",
        SOURCE,
        &["Console.WriteLine(box.Value);"],
    )
    .await;
    script.read_locals().await;
    assert_eq!(script.hover("box").await["value"], "Value = 1");
    assert_eq!(script.value("box.Value = 2").await, 2);
    assert_eq!(script.hover("box").await["value"], "Value = 2");
    let rows = script.read_locals().await;
    let row = rows.iter().find(|row| row["name"] == "box").unwrap();
    assert_eq!(row["value"], "Value = 2");
    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_distant_pages_of_arrays_and_field_lists_run_no_getters() {
    if skip_without_debug_adapter(
        "csharp_debug_distant_pages_of_arrays_and_field_lists_run_no_getters",
    ) {
        return;
    }
    const SOURCE: &str = r#"
using System.Collections.Generic;
using System.Linq;
var h = new Holder();
var ints = Enumerable.Range(0, 100_000).ToArray();
Console.WriteLine(h.Calls + ints.Length);
class Base { private List<int> items = Enumerable.Range(0, 100_000).ToList(); }
class Holder : Base
{
    public int Calls;
    private List<int> few = Enumerable.Range(0, 1_000).ToList();
    public List<int> Items => Grab();
    List<int> Grab() { Calls++; return few; }
}
"#;
    let script = pause_script(
        "dbg-distant-pages",
        SOURCE,
        &["Console.WriteLine(h.Calls + ints.Length);"],
    )
    .await;
    let locals = script.read_locals().await;
    let named = |rows: &[serde_json::Value], name: &str| {
        rows.iter()
            .find(|row| row["name"] == name)
            .unwrap_or_else(|| panic!("No variable {name} in {rows:?}"))
            .clone()
    };
    // The reference to the items themselves: netcoredbg shows a List's fields.
    async fn items(script: &Evaluating, row: &serde_json::Value) -> i64 {
        let reference = row["variablesReference"].as_i64().unwrap();
        if resolve_csharp_debug_adapter(None).unwrap().is_dncdbg() {
            return reference;
        }
        let fields = script.variables(&row["variablesReference"]).await;
        let backing = fields.iter().find(|row| row["name"] == "_items").unwrap();
        backing["variablesReference"].as_i64().unwrap()
    }
    async fn last_page(script: &Evaluating, reference: i64, size: u32, limit: u64) {
        let began = std::time::Instant::now();
        let rows = script
            .supervisor
            .debug_variables(
                script.id,
                script.pause.generation,
                reference,
                size - 100,
                100,
            )
            .await
            .unwrap();
        let elapsed = began.elapsed();
        println!("last page of {size} items in {elapsed:?}");
        assert!(elapsed < Duration::from_secs(limit), "{elapsed:?}");
        assert_eq!(rows.len(), 100);
        for (offset, row) in rows.iter().enumerate() {
            let index = size as usize - 100 + offset;
            assert_eq!(row["name"], format!("[{index}]"));
            assert_eq!(row["value"], index.to_string());
        }
    }

    // Walking a hundred thousand items' pages takes about 20 seconds.
    let ints = named(&locals, "ints")["variablesReference"]
        .as_i64()
        .unwrap();
    last_page(&script, ints, 100_000, 5).await;

    // Expanding `h` calls the getter, once.
    let members = script
        .variables(&named(&locals, "h")["variablesReference"])
        .await;
    let property = items(&script, &named(&members, "Items")).await;
    // A private field of a base class, which netcoredbg lists apart.
    if resolve_csharp_debug_adapter(None).unwrap().is_dncdbg() {
        let field = items(&script, &named(&members, "items")).await;
        // An evaluation in between discards the Locals that the path starts at.
        assert_eq!(script.value("h.Calls").await, 1);
        last_page(&script, field, 100_000, 5).await;
    }
    last_page(&script, property, 1_000, 30).await;
    assert_eq!(script.value("h.Calls").await, 1);
    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_evaluation_runs_an_expression_exactly_once() {
    if skip_without_debug_adapter("csharp_debug_evaluation_runs_an_expression_exactly_once") {
        return;
    }

    const SOURCE: &str = r#"
using System.Collections.Generic;
var c = new Counter();
var people = new List<Person> { new("Ada", 36), new("Bo", 12), new("Cy", 51) };
Console.WriteLine(c.Calls);

record Person(string Name, int Age);

class Counter
{
    public int Calls;
    public int Bump => ++Calls;
    public int ThrowNI() { Calls += 100; throw new NotImplementedException(); }
    public int Take(double value) => 1;
}
"#;

    let script = pause_script("dbg-once", SOURCE, &["Console.WriteLine(c.Calls);"]).await;

    // `Bump` runs once, then the exception is the result.
    assert_eq!(
        script.error("c.Bump + c.ThrowNI()").await,
        "NotImplementedException: The method or operation is not implemented."
    );
    assert_eq!(script.value("c.Calls").await, 101);
    // What does not compile runs nothing.
    for (expression, diagnostic) in [
        ("nope.Cont", "CS0103: The name 'nope' does not exist"),
        (
            "c.Bump + nope.Cont",
            "CS0103: The name 'nope' does not exist",
        ),
        ("c.Bump + c.Missing", "CS1061"),
        ("c.Bump + )", "CS"),
    ] {
        let message = script.error(expression).await;
        assert!(message.starts_with(diagnostic), "{expression}: {message}");
    }
    assert_eq!(script.value("c.Calls").await, 101);
    // Expressions netcoredbg would run part of, then fail.
    assert_eq!(script.value("c.Take(c.Bump)").await, 1);
    assert_eq!(script.value("c.Bump + 1 + Math.Abs(1)").await, 105);
    assert_eq!(script.value("c.Bump + people.Count(p => true)").await, 107);
    assert_eq!(script.value("c.Calls").await, 104);

    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_first_slow_evaluation_has_the_whole_time_limit() {
    if skip_without_debug_adapter("csharp_debug_first_slow_evaluation_has_the_whole_time_limit") {
        return;
    }

    const SOURCE: &str = r#"
var c = new Counter();
Console.WriteLine(c.Calls);

class Counter
{
    public int Calls;
    public int Slow() { Thread.Sleep(4500); Calls++; return 42; }
}
"#;

    let script = pause_script("dbg-slow-first", SOURCE, &["Console.WriteLine(c.Calls);"]).await;
    // Compiling it must not count against the 5s the code may run for.
    assert_eq!(script.value("c.Slow()").await, 42);
    assert_eq!(script.value("c.Calls").await, 1);
    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_a_slow_compile_runs_nothing() {
    if skip_without_debug_adapter("csharp_debug_a_slow_compile_runs_nothing") {
        return;
    }

    const SOURCE: &str = r#"
var c = new Counter();
Console.WriteLine(c.Calls);

class Counter
{
    public int Calls;
    public int Bump => ++Calls;
}
"#;

    let script = pause_script("dbg-slow-compile", SOURCE, &["Console.WriteLine(c.Calls);"]).await;
    // `Sum` has many overloads, and each level of lambdas multiplies the work
    // Roslyn does to choose between them.
    let mut expression = "c.Bump".to_owned();
    for level in 0..12 {
        expression = format!("new[] {{ 1 }}.Sum(x{level} => {expression})");
    }
    assert_eq!(
        script.error(&expression).await,
        "Compiling the expression took too long and was stopped, so nothing was run."
    );
    assert_eq!(script.value("c.Calls").await, 0);
    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_evaluation_refuses_only_real_uses_of_frame_locals() {
    if skip_without_debug_adapter("csharp_debug_evaluation_refuses_only_real_uses_of_frame_locals")
    {
        return;
    }

    const SOURCE: &str = r#"
var work = new Work();
work.Run();

class Holder
{
    public int span = 5;
    public int x;
}

class Work
{
    static int native = 99;

    public void Run()
    {
        var x = 5;
        var y = 6;
        var holder = new Holder();
        System.Span<int> span = stackalloc int[2];
        nint native = 3;
        Console.WriteLine(x + y + span.Length + (int)native);
    }
}
"#;

    let script = pause_script(
        "dbg-names",
        SOURCE,
        &["Console.WriteLine(x + y + span.Length + (int)native);"],
    )
    .await;

    // The name of a local that can't be read, where it is not that local.
    assert_eq!(script.value("\"span\"").await, "span");
    assert_eq!(script.value("holder.span /* native */").await, 5);
    assert_eq!(
        script
            .value("new[] { 1, 2 }.Select(span => span * 10).Sum()")
            .await,
        30
    );
    assert_eq!(script.value("new Holder { span = 8 }.span").await, 8);
    // Using one runs nothing, even where a field has the same name.
    for (expression, name) in [
        ("span.Length", "span"),
        ("x + (int)native", "native"),
        ("native", "native"),
    ] {
        let message = script.error(expression).await;
        assert!(
            message.starts_with(&format!(
                "Could not read the local '{name}', so nothing was run."
            )),
            "{expression}: {message}"
        );
    }

    // A lambda's own local is not the frame's.
    assert_eq!(
        script
            .value("((Func<int>)(() => { var x = 1; x++; return x; }))()")
            .await,
        2
    );
    assert_eq!(
        script
            .value("((Func<int, int>)(y => { y += 1; return y; }))(1)")
            .await,
        2
    );
    assert_eq!(script.value("new Holder { x = 4 }.x").await, 4);
    for (expression, name) in [
        ("x = 1", "x"),
        ("x++", "x"),
        ("--y", "y"),
        ("y += 2", "y"),
        ("(x, y) = (1, 2)", "x"),
        ("int.TryParse(\"1\", out x)", "x"),
        ("((Func<int>)(() => { x = 1; return x; }))()", "x"),
    ] {
        assert_eq!(
            script.error(expression).await,
            format!("Changing the local variable '{name}' isn't supported while paused."),
            "{expression}"
        );
    }
    assert_eq!(script.value("x + y").await, 11);
    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_unreadable_this_is_named_only_for_bare_members() {
    if skip_without_debug_adapter("csharp_debug_unreadable_this_is_named_only_for_bare_members") {
        return;
    }

    const SOURCE: &str = r#"
var buffer = new Buffer { Size = 3 };
buffer.Read();

ref struct Buffer
{
    public int Size;
    public int Read()
    {
        Console.WriteLine(Size);
        return Size;
    }
}
"#;

    let script = pause_script("dbg-ref-this", SOURCE, &["Console.WriteLine(Size);"]).await;
    const NOTE: &str = "Could not read the local 'this'";

    // A member written bare is where the missing `this` matters.
    let message = script.error("Size").await;
    assert!(message.contains("CS0103"), "{message}");
    assert_eq!(message.matches(NOTE).count(), 1, "{message}");
    // Other failures say nothing about it, and a written `this` says it once.
    let message = script.error("1 +").await;
    assert!(!message.contains(NOTE), "{message}");
    let message = script.error("this.ToString()").await;
    assert_eq!(message.matches(NOTE).count(), 1, "{message}");
    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_evaluation_refuses_writes_that_would_only_change_a_copy() {
    if skip_without_debug_adapter(
        "csharp_debug_evaluation_refuses_writes_that_would_only_change_a_copy",
    ) {
        return;
    }

    const SOURCE: &str = r#"
using System.Collections.Generic;
var pair = (1, "one");
var point = new Point { X = 1 };
var outer = new Outer();
var person = new Person { Age = 30 };
var holder = new Holder();
var points = new[] { new Point() };
var segment = new ArraySegment<int>(new[] { 1, 2 });
var buffer = new Buffer();
var numbers = new List<int> { 1, 2 }.GetEnumerator();
object boxed = new Point { X = 1 };
Point? maybe = new Point { X = 1 };
var when = new DateTime(2026, 1, 2);
Console.WriteLine(pair.Item1 + point.X + outer.Inner.X + person.Age + holder.Point.X);
Console.WriteLine(string.Concat(points.Length, segment.Count, buffer[0], numbers.Current, boxed, maybe, when));
point.Inside();

struct Point
{
    public int X;
    public int Count { get; set; }
    public void Move() => X++;
    public readonly int Twice() => X * 2;
    public int Length() => X;
    public void Inside()
    {
        Console.WriteLine(X);
    }
}
struct Outer
{
    public Point Inner;
    public Holder Held;
    public Outer() => Held = new Holder();
}
class Person
{
    public int Age { get; set; }
}
class Holder
{
    public Point Point;
    public int Touched;
    public int Touch() => ++Touched;
}
[System.Runtime.CompilerServices.InlineArray(2)]
struct Buffer
{
    private int element;
}
static class Extensions
{
    public static void Reset(this ref Point point) => point.X = 0;
}
"#;

    let mut script = pause_script(
        "dbg-copies",
        SOURCE,
        &[
            "Console.WriteLine(pair.Item1 + point.X + outer.Inner.X + person.Age + holder.Point.X);",
            "Console.WriteLine(string.Concat(points.Length, segment.Count, buffer[0], numbers.Current, boxed, maybe, when));",
            "Console.WriteLine(X);",
        ],
    )
    .await;

    for (expression, target, local) in [
        ("pair.Item1 = 5", "pair.Item1", "pair"),
        ("point.X = 5", "point.X", "point"),
        ("point.X += 1", "point.X", "point"),
        ("point.X++", "point.X", "point"),
        ("--(point).X", "(point).X", "point"),
        ("point.Count = 5", "point.Count", "point"),
        ("outer.Inner.X = 1", "outer.Inner.X", "outer"),
        ("outer.Held = null", "outer.Held", "outer"),
        ("int.TryParse(\"5\", out point.X)", "point.X", "point"),
        ("Interlocked.Increment(ref point.X)", "point.X", "point"),
        ("(person.Age, pair.Item1) = (1, 2)", "pair.Item1", "pair"),
        ("buffer[0] = 1", "buffer[0]", "buffer"),
        ("boxed.X = 5", "boxed.X", "boxed"),
        // The paused script's code must not run before the refusal.
        ("holder.Touch() + (point.X = 5)", "point.X", "point"),
    ] {
        assert_eq!(
            script.error(expression).await,
            format!(
                "Changing '{target}' would only affect a copy of '{local}', so nothing was run."
            ),
            "{expression}"
        );
    }
    assert_eq!(script.value("holder.Touched").await, 0);

    for (expression, method, receiver, local) in [
        ("point.Move()", "Move", "point", "point"),
        ("outer.Inner.Move()", "Move", "outer.Inner", "outer"),
        ("point.Reset()", "Reset", "point", "point"),
        ("numbers.MoveNext()", "MoveNext", "numbers", "numbers"),
        ("maybe?.Move()", "Move", "maybe", "maybe"),
        ("point.Length()", "Length", "point", "point"),
    ] {
        let message = script.error(expression).await;
        assert!(
            message.starts_with(&format!(
                "'{method}' could change '{receiver}', but it would only affect a copy of '{local}', so nothing was run."
            )),
            "{expression}: {message}"
        );
    }

    // Calls that can't change the copy, or that ask for one.
    assert_eq!(script.value("((Point)point).Length()").await, 1);
    assert_eq!(script.value("point.Twice()").await, 2);
    assert_eq!(script.value("pair.ToString()").await, "(1, one)");
    assert_eq!(script.value("point.Equals(point)").await, true);
    assert_eq!(script.value("when.AddDays(1).Day").await, 3);
    assert_eq!(script.value("maybe.GetValueOrDefault().X").await, 1);
    // A value that isn't a frame local's is nobody's to keep.
    assert_eq!(script.value("new Point { X = 4 }.X").await, 4);
    assert_eq!(script.value("(pair with { Item1 = 7 }).Item1").await, 7);

    // Writes that reach the heap change the paused script.
    assert_eq!(script.value("outer.Held.Point.X = 3").await, 3);
    assert_eq!(script.value("holder.Point.X = 8").await, 8);
    assert_eq!(script.value("points[0].X = 9").await, 9);
    assert_eq!(script.value("segment[0] = 6").await, 6);
    assert_eq!(script.value("person.Age = 31").await, 31);

    script.step_over().await;
    script.read_locals().await;
    let person = script.hover("person").await;
    let fields = script.variables(&person["variablesReference"]).await;
    assert!(
        fields
            .iter()
            .any(|row| row["name"] == "Age" && row["value"] == "31"),
        "{fields:?}"
    );
    assert_eq!(script.value("holder.Point.X").await, 8);
    assert_eq!(script.value("points[0].X").await, 9);
    assert_eq!(script.value("segment.Array[0]").await, 6);
    assert_eq!(
        script.value("point.X + pair.Item1 + outer.Inner.X").await,
        2
    );

    // In a struct's method `this` is a copy too, also when written bare.
    script.resume().await;
    for (expression, target) in [("this.X = 5", "this.X"), ("X++", "this.X")] {
        assert_eq!(
            script.error(expression).await,
            format!("Changing '{target}' would only affect a copy of 'this', so nothing was run.")
        );
    }
    assert!(script
        .error("Move()")
        .await
        .starts_with("'Move' could change 'this', but it would only affect a copy of 'this'"));
    assert_eq!(script.value("X + Twice()").await, 3);

    script
        .supervisor
        .debug_continue(script.id, None)
        .await
        .unwrap();
    let (result, errors) = script.finish().await;
    assert!(result.ok, "{errors}");
}

#[tokio::test]
async fn csharp_debug_labels_what_an_evaluation_writes() {
    if skip_without_debug_adapter("csharp_debug_labels_what_an_evaluation_writes") {
        return;
    }

    const SOURCE: &str = r#"
var number = 1;
Console.WriteLine("script-" + number);
Console.WriteLine("after-" + number);

class Counter
{
    public static int Spin() { while (true) { } }
}
"#;

    let mut script = pause_script(
        "dbg-origin",
        SOURCE,
        &[
            "Console.WriteLine(\"script-\" + number);",
            "Console.WriteLine(\"after-\" + number);",
        ],
    )
    .await;

    script.evaluate("Console.WriteLine(\"from-box\")").await;
    assert_eq!(script.written("from-box").await["origin"], "evaluate");
    script.evaluate("\"dumped-\".Dump() + number").await;
    assert_eq!(script.written("dumped-").await["origin"], "evaluate");

    // An aborted evaluation must not leave the label on the script's output.
    assert_eq!(
        script.error("Counter.Spin()").await,
        "The evaluation took too long and was stopped."
    );
    // Not `resume`, which would read past the output while waiting for the pause.
    script
        .supervisor
        .debug_continue(script.id, Some(script.pause.thread_id))
        .await
        .unwrap();
    assert!(script.written("script-1").await.get("origin").is_none());

    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_evaluates_in_every_kind_of_script_frame() {
    if skip_without_debug_adapter("csharp_debug_evaluates_in_every_kind_of_script_frame") {
        return;
    }

    const SOURCE: &str = r#"
var top = 10;
var holder = new Holder();
Local(1);
await Task.Delay(1);
Util.Work(3);
for (var i = 0; i < 5; i++)
{
    GC.Collect();
    GC.WaitForPendingFinalizers();
}
holder.Run();

void Local(int p)
{
    Action later = () => Console.WriteLine(top + p);
    later();
}

class Holder
{
    private int hidden = 7;
    public void Run()
    {
        var local = 4;
        Console.WriteLine(local);
    }
}

static class Util
{
    static int counter = 41;
    const int Limit = 9;
    static int Add(int a) => a + counter;
    enum Kind { A, B }
    class Node { public int Value = 3; }
    public static void Work(int amount)
    {
        Console.WriteLine(amount);
    }
}
"#;

    let mut script = pause_script(
        "dbg-frames",
        SOURCE,
        &[
            "later();",
            "Console.WriteLine(amount);",
            "Console.WriteLine(local);",
        ],
    )
    .await;

    // A local function that shares variables with the top level.
    assert_eq!(script.value("top + p").await, 11);

    // A static method, after an `await`: its class's members written bare.
    script.resume().await;
    assert_eq!(script.value("Add(amount) + Limit").await, 53);
    assert_eq!(script.value("counter").await, 41);
    assert_eq!(script.value("new Node().Value").await, 3);
    assert_eq!(script.value("Kind.B.ToString()").await, "B");

    // Collecting the assemblies of those evaluations would stop netcoredbg
    // finding the helper that reads `this`.
    script.resume().await;
    assert_eq!(script.value("local + hidden").await, 11);
    assert_eq!(script.value("this.hidden").await, 7);

    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_evaluation_timeout_keeps_the_session_and_a_second_ends_it() {
    if skip_without_debug_adapter(
        "csharp_debug_evaluation_timeout_keeps_the_session_and_a_second_ends_it",
    ) {
        return;
    }

    const SOURCE: &str = r#"
var c = new Counter();
var number = 1;
number += 1;
Console.WriteLine(number);

class Counter
{
    public int Calls;
    public int Slow { get { Calls++; while (true) { } } }
}
"#;

    let mut script = pause_script("dbg-timeout", SOURCE, &["number += 1;"]).await;
    assert_eq!(
        script.error("c.Slow").await,
        "The evaluation took too long and was stopped."
    );
    assert_eq!(script.value("c.Calls").await, 1, "no retry");
    assert_eq!(script.value("new[] { number }.Sum()").await, 1);
    script.step_over().await;
    assert_eq!(script.value("number").await, 2);

    // A second abort.
    let ended = script
        .supervisor
        .debug_evaluate(
            script.id,
            script.pause.generation,
            script.pause.frames[0].id,
            "new Func<int>(() => { while (true) { } })()",
            false,
        )
        .await;
    println!("second timeout -> {ended:?}");
    assert!(ended.unwrap_err().contains("session was ended"));
    let (result, errors) = script.finish().await;
    assert!(result.stopped && !result.ok);
    assert!(errors.contains("session was ended"), "{errors}");
}

#[tokio::test]
async fn csharp_debug_condition_abort_counts_toward_evaluation_limit() {
    if skip_without_debug_adapter("csharp_debug_condition_abort_counts_toward_evaluation_limit")
        || !resolve_csharp_debug_adapter(None).unwrap().is_dncdbg()
    {
        return;
    }
    const SOURCE: &str = r#"
var c = new Counter();
var number = 1;
number += 1;
Console.WriteLine(number);
class Counter
{
    public int Calls;
    public bool Slow { get { Calls++; while (true) { } } }
}
"#;
    let mut script = pause_script("dbg-condition-timeout", SOURCE, &["var number = 1;"]).await;
    let condition = DebugBreakpoint {
        line: 4,
        condition: Some("c.Slow".into()),
        revision: Some(1),
    };
    script
        .supervisor
        .debug_set_breakpoints(script.id, &[condition.clone(), 5.into()])
        .await
        .unwrap();
    script
        .supervisor
        .debug_continue(script.id, Some(script.pause.thread_id))
        .await
        .unwrap();
    let failure = timeout(Duration::from_secs(25), async {
        loop {
            match script.events.recv().await.unwrap() {
                DebugEvent::BreakpointError {
                    breakpoint,
                    message,
                } => break (breakpoint, message),
                DebugEvent::Paused { line, .. } => panic!("Unexpected pause at {line:?}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        failure,
        (
            condition,
            "The evaluation took too long and was stopped.".into()
        )
    );
    script.pause = next_pause(&mut script.events, &mut script.dumps, &mut script.stops).await;
    assert_eq!(script.pause.line, Some(5));
    assert_eq!(script.value("c.Calls").await, 1);

    let started = std::time::Instant::now();
    let ended = script
        .supervisor
        .debug_evaluate(
            script.id,
            script.pause.generation,
            script.pause.frames[0].id,
            "new Func<int>(() => { while (true) { } })()",
            false,
        )
        .await
        .unwrap_err();
    let elapsed = started.elapsed();
    println!("second abort after a condition: {elapsed:.3?} -> {ended}");
    assert!(
        ended.contains("A second evaluation took too long"),
        "{ended}"
    );
    assert!(elapsed < Duration::from_secs(15), "{elapsed:?}");
    let (result, stderr) = script.finish().await;
    assert!(result.stopped && !result.ok);
    assert!(stderr.contains("session was ended"), "{stderr}");
}

#[tokio::test]
async fn csharp_debug_getter_abort_in_variables_counts_as_a_timeout() {
    if skip_without_debug_adapter("csharp_debug_getter_abort_in_variables_counts_as_a_timeout") {
        return;
    }

    const SOURCE: &str = r#"
var c = new Counter();
Console.WriteLine(c.Number);

class Counter
{
    public int Number = 7;
    public int Slow { get { while (true) { } } }
}
"#;

    let script = pause_script("dbg-slow-row", SOURCE, &["Console.WriteLine(c.Number);"]).await;
    script.read_locals().await;
    let c = script.hover("c").await;
    let rows = script.variables(&c["variablesReference"]).await;
    let value = |name: &str| rows.iter().find(|row| row["name"] == name).unwrap()["value"].clone();
    assert_eq!(value("Number"), "7");
    assert_eq!(value("Slow"), "<error>");

    let ended = script
        .supervisor
        .debug_evaluate(
            script.id,
            script.pause.generation,
            script.pause.frames[0].id,
            "c.Slow",
            false,
        )
        .await;
    assert!(ended.unwrap_err().contains("session was ended"));
    let (result, errors) = script.finish().await;
    assert!(result.stopped && !result.ok, "{errors}");
}

#[tokio::test]
async fn csharp_debug_helper_reset_empties_its_value_slots() {
    if skip_without_debug_adapter("csharp_debug_helper_reset_empties_its_value_slots") {
        return;
    }

    const SOURCE: &str = r#"
var held = new System.Collections.DictionaryEntry("key", new Thing());
Console.WriteLine(held.Key);

class Thing { }
"#;

    let script = pause_script("dbg-slots", SOURCE, &["Console.WriteLine(held.Key);"]).await;
    const SLOT: &str = "CodingPad.Kernel.DebugEval.Box<System.Collections.DictionaryEntry>.Value";
    // As after an evaluation that stopped before `Take<T>`.
    script
        .raw(
            "setExpression",
            serde_json::json!({ "expression": SLOT, "value": "held" }),
        )
        .await;
    let key = serde_json::json!({ "expression": format!("{SLOT}.Key") });
    assert_eq!(
        script.raw("evaluate", key.clone()).await["result"],
        "\"key\""
    );
    script
        .raw(
            "evaluate",
            serde_json::json!({ "expression": "CodingPad.Kernel.DebugEval.Reset()" }),
        )
        .await;
    assert_eq!(script.raw("evaluate", key).await["result"], "null");

    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_evaluation_that_ends_the_process_ends_the_session_cleanly() {
    if skip_without_debug_adapter(
        "csharp_debug_evaluation_that_ends_the_process_ends_the_session_cleanly",
    ) {
        return;
    }

    const SOURCE: &str = r#"
var number = 1;
Console.WriteLine(number);
"#;

    let script = pause_script("dbg-exit", SOURCE, &["Console.WriteLine(number);"]).await;
    let ended = script
        .supervisor
        .debug_evaluate(
            script.id,
            script.pause.generation,
            script.pause.frames[0].id,
            "Environment.Exit(3)",
            false,
        )
        .await;
    println!("exit -> {ended:?}");
    let (result, errors) = script.finish().await;
    assert!(!result.ok);
    assert!(errors.contains("ended while evaluating"), "{errors}");
}

/// Issue #196: every module and thread the adapter reported while the kernel was
/// connecting dropped its socket. The window only opens under CPU pressure, so
/// run it on few CPUs, as CI has:
///
/// ```text
/// taskset -c 0-3 cargo test -p codingpad-kernel-core --test csharp_debug \
///     csharp_debug_kernel_connects_under_load -- --ignored --exact --nocapture
/// ```
#[tokio::test(flavor = "multi_thread")]
#[ignore = "slow: 240 debug sessions under CPU load"]
async fn csharp_debug_kernel_connects_under_load() {
    if skip_without_debug_adapter("csharp_debug_kernel_connects_under_load") {
        return;
    }
    const ROUNDS: usize = 30;
    const PARALLEL: usize = 8;

    let busy = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let burners: Vec<_> = (0..std::thread::available_parallelism().unwrap().get())
        .map(|_| {
            let busy = Arc::clone(&busy);
            std::thread::spawn(move || {
                while busy.load(std::sync::atomic::Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            })
        })
        .collect();

    let supervisor = Arc::new(Supervisor::default());
    let mut failures = Vec::new();
    for round in 1..=ROUNDS {
        let sessions: Vec<_> = (0..PARALLEL)
            .map(|index| {
                let supervisor = Arc::clone(&supervisor);
                tokio::spawn(async move {
                    timeout(
                        Duration::from_secs(120),
                        supervisor.debug_language_at_with_data(
                            &format!("dbg-load-{index}"),
                            "var x = 1;\n",
                            Language::Csharp,
                            None,
                            &[],
                            None,
                            |_| {},
                        ),
                    )
                    .await
                })
            })
            .collect();
        for session in sessions {
            match session.await.expect("debug task panicked") {
                Ok(Ok(result)) if result.ok => {}
                other => failures.push(format!("round {round}: {other:?}")),
            }
        }
        eprintln!("{} sessions, {} failed", round * PARALLEL, failures.len());
    }

    busy.store(false, std::sync::atomic::Ordering::Relaxed);
    for burner in burners {
        burner.join().unwrap();
    }
    supervisor.shutdown().await;
    assert!(
        failures.is_empty(),
        "{} of {} debug sessions failed: {failures:#?}",
        failures.len(),
        ROUNDS * PARALLEL
    );
}

const THROWING: &str = r#"var caught = 0;
void Fail(string reason) => throw new InvalidOperationException(reason);
try { throw new ArgumentException("caught here"); }
catch (ArgumentException) { caught++; }
try { int.Parse("nope"); }
catch (FormatException) { caught++; }
Console.WriteLine($"caught {caught}");
Fail("nobody catches this");
"#;

#[tokio::test]
async fn csharp_debug_uncaught_exceptions_pause_where_they_are_thrown() {
    if skip_without_debug_adapter("csharp_debug_uncaught_exceptions_pause_where_they_are_thrown") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut script =
        pause_script_with(dir, "uncaught", THROWING, &[], &["user-unhandled"], false).await;

    // The two exceptions that the script catches went by.
    script.assert_paused_on(2, "System.InvalidOperationException", "nobody catches this");
    let stack: Vec<_> = script
        .pause
        .frames
        .iter()
        .map(|frame| (frame.name.as_str(), frame.line))
        .collect();
    assert_eq!(stack, [("Fail()", Some(2)), ("<top-level>", Some(8))]);

    // The pause is like any other, whatever an evaluation throws.
    let locals = script.read_locals().await;
    assert!(
        locals.iter().any(|row| row["name"] == "reason"),
        "{locals:?}"
    );
    assert_eq!(script.value("reason.Length").await, 19);
    let thrown = script.evaluate("int.Parse(reason)").await;
    assert!(thrown.to_string().contains("FormatException"), "{thrown}");
    assert_eq!(script.value("reason.Length").await, 19);
    assert_eq!(script.stops, 1);

    // The script still ends as it does under Run.
    script
        .supervisor
        .debug_continue(script.id, None)
        .await
        .unwrap();
    let error = script.written("nobody catches this").await;
    assert_eq!(error["node"]["type"], "InvalidOperationException");
    assert_eq!(error["node"]["traceback"][0]["line"], 2);
    let (result, errors) = script.finish().await;
    assert!(!result.ok && !result.stopped, "{errors}");
}

#[tokio::test]
async fn csharp_debug_all_exceptions_pause_even_when_caught() {
    if skip_without_debug_adapter("csharp_debug_all_exceptions_pause_even_when_caught") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut script = pause_script_with(dir, "all", THROWING, &[], &["all"], true).await;
    script.assert_paused_on(3, "System.ArgumentException", "caught here");
    assert!(script.pause.all_frames[0].script);

    // Stepping goes on where the exception is caught, which .NET 11 refuses to.
    let step = script.supervisor.debug_step_over(script.id, None).await;
    println!("step from an exception: {step:?}");
    match step {
        Ok(()) => {
            script.pause =
                next_pause(&mut script.events, &mut script.dumps, &mut script.stops).await;
            assert_eq!(
                (script.pause.line, script.pause.reason.as_str()),
                (Some(4), "step")
            );
            assert_eq!(script.pause.exception, None);
        }
        Err(error) => {
            assert!(error.contains("can't step from this exception"), "{error}");
            // The pause is still there. (netcoredbg has no locals at this one.)
            assert_eq!(script.value("1 + 1").await, 2);
        }
    }

    // Thrown by the library, so shown at the line that called it.
    script.resume().await;
    assert_eq!(script.pause.line, Some(5));
    let exception = script.pause.exception.as_ref().unwrap();
    assert_eq!(exception.id, "System.FormatException");
    assert!(exception.description.contains("nope"), "{exception:?}");
    assert!(!script.pause.all_frames[0].script);
    assert_eq!(script.pause.frames[0].name, "<top-level>");
    assert_eq!(script.value("caught").await, 1);

    // Turned off while paused: the uncaught one no longer pauses either.
    script.break_on(&[]).await;
    script
        .supervisor
        .debug_continue(script.id, None)
        .await
        .unwrap();
    script.output("caught 2").await;
    let (result, errors) = script.finish().await;
    assert!(!result.ok && !result.stopped, "{errors}");
}

#[tokio::test]
async fn csharp_debug_exceptions_pause_in_async_code_and_other_threads() {
    if skip_without_debug_adapter("csharp_debug_exceptions_pause_in_async_code_and_other_threads") {
        return;
    }
    let source = r#"var ready = 1;
async Task Load() { await Task.Yield(); throw new TimeoutException("too late"); }
try { await Load(); } catch (TimeoutException) { }
var thread = new Thread(() => throw new InvalidOperationException("elsewhere"));
thread.Start();
thread.Join();
"#;
    let dir = tempfile::tempdir().unwrap();
    let mut script = pause_script_with(dir, "async", source, &["var ready = 1;"], &[], false).await;
    assert_eq!(script.pause.exception, None);
    script.break_on(&["all"]).await;
    script.resume().await;
    script.assert_paused_on(2, "System.TimeoutException", "too late");

    script.break_on(&["user-unhandled"]).await;
    script.resume().await;
    script.assert_paused_on(4, "System.InvalidOperationException", "elsewhere");
    script.supervisor.shutdown().await;
}

#[tokio::test]
async fn csharp_debug_results_stay_explorable_after_breaking_on_exceptions() {
    if skip_without_debug_adapter(
        "csharp_debug_results_stay_explorable_after_breaking_on_exceptions",
    ) {
        return;
    }
    let source = r#"var before = 1;
new Broken().Dump();
class Broken { public int Value => throw new InvalidOperationException("broken getter"); }
"#;
    let dir = tempfile::tempdir().unwrap();
    let mut script = pause_script_with(dir, "lazy", source, &["var before = 1;"], &[], false).await;
    script.break_on(&["all"]).await;
    script
        .supervisor
        .debug_continue(script.id, None)
        .await
        .unwrap();
    let dump = script.written("lazy").await;
    let handle = dump["node"]["fields"][0]["value"]["handle"]
        .as_str()
        .unwrap()
        .to_owned();
    let result = timeout(Duration::from_secs(30), &mut script.run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(result.ok);

    // Toggling now must not reach the kernel, which nobody would resume.
    script.break_on(&["all"]).await;
    let page = timeout(
        Duration::from_secs(10),
        script.supervisor.expand(script.id, &handle, None, None),
    )
    .await
    .expect("The retained kernel paused on an exception")
    .unwrap();
    assert!(
        page.node.to_string().contains("broken getter"),
        "{}",
        page.node
    );
    script.supervisor.shutdown().await;
}
