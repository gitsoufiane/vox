//! Argument parsing through the real binary. An empty VOX_HOME and `-o` mean no audio plays.

use std::process::Command;

fn say(args: &[&str]) -> String {
    let home = std::env::temp_dir().join(format!("vox-cli-{}", std::process::id()));
    let out = Command::new(env!("CARGO_BIN_EXE_vox"))
        .arg("say")
        .args(args)
        .env("VOX_HOME", &home)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn options_work_on_both_sides_of_the_text() {
    for args in [
        &["hi", "-o", "x.wav", "-s", "1.5"][..],
        &["-o", "x.wav", "hi there", "--no-wait"],
        &["- first item", "-o", "x.wav"],
        &["-5 degrees", "-o", "x.wav"],
        &["---\ntitle", "-o", "x.wav"],
        &["-- John", "-o", "x.wav"],
        &["-.5 volts", "-o", "x.wav"],
        &["-o", "x.wav", "--", "-5", "degrees"],
    ] {
        // Parsing passed: the run got as far as loading a model.
        assert!(say(args).contains("not installed"), "{args:?}");
    }
    assert!(say(&["--sped", "2", "hi", "-o", "x.wav"]).contains("unexpected argument"));
}
