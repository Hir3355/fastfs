use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_fastfs-cli"))
}

#[test]
fn wide_find_keeps_native_depth_first_order_and_filters() {
    use std::path::{Path, PathBuf};
    fn visit(dir: &Path, paths: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let p = entry.path();
            if entry.file_type().unwrap().is_dir() {
                visit(&p, paths);
            } else if entry.file_name().to_str().unwrap().contains("line") {
                paths.push(p);
            }
        }
    }
    let root = std::env::temp_dir().join(format!("fastfs-read-ahead-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    for i in 0..192 {
        let d = root.join(format!("branch-{i:03}"));
        fs::create_dir(&d).unwrap();
        fs::write(d.join("日本語-line"), b"x").unwrap();
        fs::write(d.join("unused"), b"x").unwrap();
    }
    let mut expected = Vec::new();
    visit(&root, &mut expected);
    let out = cli()
        .arg("find")
        .arg(&root)
        .args(["-type", "f", "-name", "*line*"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let paths = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    assert_eq!(paths, expected);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(windows)]
#[test]
fn codex_cmd_decodes_one_transport_layer_only() {
    use std::os::windows::process::CommandExt;
    let dir = std::env::temp_dir().join(format!("fastfs-quoted-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let name = "space  日本語.txt";
    fs::write(dir.join(name), "fn  execute\nsay \"yes\"\nC:\\tmp\\\n").unwrap();
    for (raw, pattern, expected) in [
        (r#"\"fn  execute\""#, "fn  execute", "fn  execute\n"),
        (r#"\"say \\\"yes\\\"\""#, "say \"yes\"", "say \"yes\"\n"),
        (r#"\"C:\tmp\\\\\""#, "C:\\tmp\\", "C:\\tmp\\\n"),
        (r#"\"\""#, "", "fn  execute\nsay \"yes\"\nC:\\tmp\\\n"),
    ] {
        let wrapped = cli()
            .current_dir(&dir)
            .arg("--codex-cmd")
            .raw_arg(format!(r#"rg -F {raw} \"{name}\""#))
            .output()
            .unwrap();
        let normal = cli()
            .current_dir(&dir)
            .args(["rg", "-F", pattern, name])
            .output()
            .unwrap();
        assert_eq!(normal.status.code(), Some(0), "{:?}", normal.stderr);
        assert_eq!(wrapped.status.code(), Some(0), "{:?}", wrapped.stderr);
        assert_eq!(normal.stdout, expected.as_bytes());
        assert_eq!(wrapped.stdout, normal.stdout);
    }
    fs::remove_file(dir.join(name)).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn stdin_search_and_exit_status() {
    for (opts, status, expected) in [
        (vec!["-n", "match"], 0, "2:match\n"),
        (vec!["-c", "match", "-"], 0, "1\n"),
        (vec!["missing"], 1, ""),
        (vec!["["], 2, ""),
    ] {
        let mut child = cli()
            .arg("rg")
            .args(opts)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"skip\r\nmatch")
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(status));
        assert_eq!(out.stdout, expected.as_bytes());
        assert_eq!(out.stderr.is_empty(), status != 2);
    }
}

#[test]
fn file_commands_emit_text_and_separate_errors() {
    let dir = std::env::temp_dir().join(format!("fastfs-cli-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let run = |args: &[&str]| cli().current_dir(&dir).args(args).output().unwrap();
    let name = "hello world 日本語.txt";
    let touched = run(&["touch", name]);
    assert!(touched.status.success());
    fs::write(dir.join(name), "first\r\n追加\nlast").unwrap();
    for args in [vec!["ls", "."], vec!["find", ".", "-name", "*.txt"]] {
        let found = run(&args);
        assert!(found.status.success());
        assert!(
            String::from_utf8(found.stdout)
                .unwrap()
                .trim_end()
                .ends_with(name)
        );
    }
    let sed = run(&["sed", "-n", "2p", name]);
    assert!(sed.status.success());
    assert_eq!(sed.stdout, "追加\n".as_bytes());
    let rg = run(&["rg", "-n", "追加", name]);
    assert_eq!(rg.stdout, "2:追加\n".as_bytes());
    assert!(rg.status.success());
    let out = run(&["cat", "absent.txt", name]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(out.stdout, "first\n追加\nlast\n".as_bytes());
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("absent.txt")
    );
    fs::remove_file(dir.join(name)).unwrap();
    fs::remove_dir(dir).unwrap();
}
