use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

#[test]
fn stdio_discovers_tools_and_denies_ungranted_access() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_MKVCraft"))
        .arg("--mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut request = |id: u32, method: &str, params: Value| {
        let mut msg = json!({"jsonrpc":"2.0","method":method,"params":params});
        if id != 0 {
            msg["id"] = json!(id);
        }
        writeln!(input, "{msg}").unwrap();
        if id == 0 {
            return Value::Null;
        }
        let reply = rx
            .recv_timeout(Duration::from_secs(15))
            .expect("no MCP response");
        let v: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(v["id"], id);
        v
    };
    let init = request(
        1,
        "initialize",
        json!({"protocolVersion":"2025-11-25","capabilities":{},
        "clientInfo":{"name":"mkvcraft-test","version":"1"}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "MKVCraft");
    request(0, "notifications/initialized", json!({}));
    let list = request(2, "tools/list", json!({}));
    let mut names: Vec<_> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "backup",
            "capabilities",
            "check_disc",
            "check_updates",
            "close_tray",
            "drive_info",
            "drives",
            "eject",
            "firmware_catalog",
            "firmware_extract",
            "firmware_identify",
            "firmware_import",
            "firmware_library",
            "firmware_self_test",
            "firmware_sync",
            "job_status",
            "open",
            "probe_libmmbd",
            "save",
            "scan",
            "screenshot",
            "stop",
            "ui_test",
            "video_optimizer"
        ]
    );
    let mut call = |id, name: &str, args: Value| {
        request(id, "tools/call", json!({"name":name,"arguments":args}))
    };
    let caps = call(3, "capabilities", json!({}));
    for flag in [
        "input",
        "output",
        "drives",
        "tray",
        "network",
        "desktop",
        "optimizer",
    ] {
        assert_eq!(caps["result"]["structuredContent"][flag], false);
    }
    for (i, (tool, args)) in [
        ("drives", json!({})),
        ("scan", json!({"source":"movie.ts"})),
        ("check_updates", json!({})),
        ("eject", json!({"drive":"E:"})),
        ("open", json!({})),
        ("firmware_sync", json!({"folder":"local"})),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            call(4 + i as u32, tool, args)["result"]["isError"],
            true,
            "{tool}"
        );
    }
    assert_eq!(
        call(
            20,
            "video_optimizer",
            json!({"operation":"inspect","source":"a.mkv"})
        )["result"]["isError"],
        true
    );
    let report = call(10, "firmware_self_test", json!({}));
    assert!(report["result"]["structuredContent"]["report"]
        .as_str()
        .unwrap()
        .contains("checks passed"));
    assert!(call(11, "firmware_write", json!({}))["error"].is_object());
    let filtered = call(12, "firmware_catalog", json!({"model":"BDR-S12JX"}));
    let packages = filtered["result"]["structuredContent"]["packages"]
        .as_array()
        .unwrap();
    assert_eq!(
        packages
            .iter()
            .map(|i| i["revision"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["1.01", "1.03", "1.05"]
    );
    drop(input);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("MCP did not exit on EOF");
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}
