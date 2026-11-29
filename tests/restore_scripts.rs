use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn ledger_env_fingerprint_preserves_multiline_key_bytes() {
    if Command::new("python3").arg("--version").output().is_err() { return; }
    let mut child = Command::new("python3")
        .arg("scripts/ledger_env_fingerprint.py")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.as_mut().unwrap().write_all(br#"["AGHUB_LEDGER_KEY=line1\nline2","AGHUB_LEDGER_KEY_FILE=/k","AGHUB_DB=/db"]"#).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "683376e290829b482c2655745caffa7a1dccfa10afaa62dac2b42dd6c68d0f83\n/k\n/db\n");
}
