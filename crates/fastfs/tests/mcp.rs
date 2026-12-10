use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

struct Client {
    child: Child,
    output: mpsc::Receiver<String>,
    root: PathBuf,
}
impl Drop for Client {
    fn drop(&mut self) {
        self.child.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        fs::remove_dir_all(&self.root).unwrap();
    }
}
impl Client {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("fastfs-mcp-test-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_fastfs-cli"))
            .arg("mcp")
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            output,
            root,
        }
    }
    fn send(&mut self, data: Value) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{data}").unwrap();
        input.flush().unwrap();
    }
    fn request(&mut self, id: Value, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc":"2.0","method":method,"id":id,"params":params}));
        let reply: Value =
            serde_json::from_str(&self.output.recv_timeout(Duration::from_secs(10)).unwrap())
                .unwrap();
        assert_eq!(reply["id"], id);
        reply
    }
    fn call(&mut self, name: &str, args: Value) -> Value {
        self.request(
            json!("call"),
            "tools/call",
            json!({"name":name,"arguments":args}),
        )
    }
}

#[test]
fn stdio_session_reads_validates_limits_cancels_and_shuts_down() {
    let mut client = Client::new();
    assert!(client.call("ls", json!({})).get("error").is_some());
    let init = client.request(
        json!(1),
        "initialize",
        json!({"protocolVersion":"2099-01-01",
        "capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    client.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let list = client.request(json!(2), "tools/list", json!({}));
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 5);
    let name = "- 空 白.jsonl";
    fs::write(client.root.join(name), "first\r\n-SQLITE3MC\nlast").unwrap();
    for (tool, args, expected) in [
        ("cat", json!({"path":name}), "first\n-SQLITE3MC\nlast"),
        ("sed", json!({"path":name,"range":"2p"}), "-SQLITE3MC"),
        (
            "rg",
            json!({"path":name,"pattern":"-sqlite3mc","ignoreCase":true}),
            "2:-SQLITE3MC",
        ),
        ("rg", json!({"path":name,"pattern":"absent"}), ""),
        ("cat", json!({"path":name,"limit":1}), "first"),
    ] {
        let reply = client.call(tool, args.clone());
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        assert_eq!(reply["result"]["content"][0]["text"], expected);
        assert_eq!(
            reply["result"]["content"].as_array().unwrap().len(),
            if args.get("limit").is_some() { 2 } else { 1 }
        );
    }
    for (tool, args) in [
        ("ls", json!({})),
        ("find", json!({"name":"*空*","type":"f"})),
        (
            "rg",
            json!({"path":".","glob":"*.jsonl","pattern":"sqlite","ignoreCase":true,"filesWithMatches":true}),
        ),
    ] {
        let result = client.call(tool, args);
        assert!(
            result["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .ends_with(name),
            "{result}"
        );
    }
    for (tool, args) in [
        ("cat", json!({"path":"missing"})),
        ("cat", json!({"limit":2})),
        ("find", json!({"type":"z"})),
        ("ls", json!({"limit":0})),
        ("rg", json!({"pattern":"p","cmd":"echo hi"})),
    ] {
        assert_eq!(client.call(tool, args)["result"]["isError"], true);
    }
    assert_eq!(
        client.call("touch", json!({"path":"bad"}))["error"]["code"],
        -32602
    );
    assert!(!client.root.join("bad").exists());
    #[cfg(windows)]
    for path in [
        r"\\.\pipe\not-a-file",
        r"\\?\GLOBALROOT\Device\Null",
        "NUL.txt",
        "sub/CONIN$",
    ] {
        assert_eq!(
            client.call("cat", json!({"path":path}))["result"]["isError"],
            true
        );
    }
    fs::write(client.root.join("long"), "あ".repeat(100_000)).unwrap();
    let long = client.call("cat", json!({"path":"long"}));
    assert_eq!(long["result"]["content"].as_array().unwrap().len(), 2);
    assert_eq!(
        long["result"]["content"][0]["text"].as_str().unwrap().len(),
        (256 * 1024 / 3) * 3
    );

    // Hundreds of parallel rg entries: a normal limit must return the call,
    // even when the search workers also mark their native stop flag.
    for n in 0..100 {
        fs::write(client.root.join(format!("{n}.txt")), "hit\n").unwrap();
    }
    let limited = client.call("rg", json!({"glob":"*.txt","pattern":"hit","limit":2}));
    assert_eq!(
        limited["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .lines()
            .count(),
        2
    );
    // A real roomful of files, never an artificial sleep inside production code.
    for n in 0..128 {
        fs::create_dir(client.root.join(format!("dir{n}"))).unwrap();
    }
    // Queue the call and cancellation together, then verify responsiveness. A
    // reply racing cancellation is allowed by MCP, but is not awaited here.
    client.send(
        json!({"jsonrpc":"2.0","id":"abort","method":"tools/call","params":{
        "name":"find","arguments":{"path":".","name":"__unmatched__"}}}),
    );
    client.send(
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"abort"}}),
    );
    client.send(json!({"jsonrpc":"2.0","id":"next","method":"tools/call","params":{"name":"sed","arguments":{"path":name,"range":"3p"}}}));
    loop {
        let reply: Value =
            serde_json::from_str(&client.output.recv_timeout(Duration::from_secs(10)).unwrap())
                .unwrap();
        if reply["id"] == "abort" {
            continue;
        }
        assert_eq!(reply["id"], "next");
        assert_eq!(reply["result"]["content"][0]["text"], "last");
        break;
    }
    client.child.stdin.take();
    assert!(matches!(
        client.output.recv_timeout(Duration::from_secs(5)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    assert!(client.child.wait().unwrap().success());
}
