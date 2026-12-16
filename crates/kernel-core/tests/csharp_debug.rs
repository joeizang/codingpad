use codingpad_kernel_core::{
    canonical_script_path, resolve_netcoredbg,
    secrets::{SecretStore, Vault},
    DebugEvent, KernelEvent, Language, Supervisor,
};
use std::{
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::{sync::mpsc, time::timeout};

fn skip_without_netcoredbg(test_name: &str) -> bool {
    match resolve_netcoredbg(None) {
        Ok(_) => false,
        Err(reason) => {
            eprintln!("SKIPPING {test_name}: {reason}");
            true
        }
    }
}

#[tokio::test]
async fn csharp_debug_pauses_at_two_breakpoints_continues_and_run_ignores_breakpoints() {
    if skip_without_netcoredbg(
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
            sup.debug_language_at_with_data(
                "dbg-two",
                source,
                Language::Csharp,
                Some(&path_clone),
                &[2, 4],
                None,
                move |event| {
                    let _ = tx.send(event);
                },
            )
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
    if skip_without_netcoredbg(
        "csharp_debug_unsaved_script_stop_while_paused_keeps_warm_kernel_intact",
    ) {
        return;
    }

    let supervisor = Arc::new(Supervisor::default());

    // Prime the warm kernel's cache via normal Run.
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

    // Start a Debug session on an unsaved script (path = None) and stop while paused.
    let source = "var x = 1;\nvar y = x + 1;\ny.Dump();\n";
    let (tx, mut rx) = mpsc::unbounded_channel::<DebugEvent>();
    let sup = Arc::clone(&supervisor);
    let handle = tokio::spawn(async move {
        sup.debug_language_at_with_data(
            "dbg-warm",
            source,
            Language::Csharp,
            None,
            &[2],
            None,
            move |event| {
                let _ = tx.send(event);
            },
        )
        .await
    });

    let paused_line = timeout(Duration::from_secs(30), async {
        while let Some(event) = rx.recv().await {
            if let DebugEvent::Paused { line, .. } = event {
                return line;
            }
        }
        None
    })
    .await
    .expect("Timed out waiting for pause on unsaved script");
    assert_eq!(paused_line, Some(2));

    // Stop while paused must end cleanly without hanging.
    timeout(Duration::from_secs(10), supervisor.stop("dbg-warm"))
        .await
        .expect("Stop while paused hung");

    let debug_result = timeout(Duration::from_secs(10), handle)
        .await
        .expect("Debug task did not finish after Stop")
        .expect("Debug task panicked")
        .expect("Stop should return RunResult, not Err");
    assert!(debug_result.stopped);
    assert!(!debug_result.ok);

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

    // Non-C# languages return a clear error instead of starting a session.
    let unsupported = supervisor
        .debug_language_at_with_data(
            "py-1",
            "print(1)",
            Language::Python,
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
    if skip_without_netcoredbg(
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
        sup.debug_language_at_with_data(
            "dbg-expand",
            pause_source,
            Language::Csharp,
            None,
            &[2],
            None,
            move |event| {
                let _ = tx.send(event);
            },
        )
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
    if skip_without_netcoredbg("csharp_debug_applies_breakpoints_toggled_during_startup") {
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
        sup.debug_language_at_with_data(
            "dbg-queued",
            source,
            Language::Csharp,
            None,
            &[],
            None,
            move |event| {
                let _ = tx.send(event);
            },
        )
        .await
    });

    // Wait until debug startup is inside secret resolution (before DAP starts),
    // then toggle line 2 while the session is still starting.
    tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .expect("debug startup never entered secret resolution");
    supervisor
        .debug_set_breakpoints("dbg-queued", &[2])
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
    if skip_without_netcoredbg(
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
