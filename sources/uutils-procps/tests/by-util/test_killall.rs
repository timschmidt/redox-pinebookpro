// This file is part of the uutils procps package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

#[cfg(unix)]
use uutests::new_ucmd;

#[cfg(unix)]
#[test]
fn test_no_args() {
    new_ucmd!()
        .fails()
        .code_is(1)
        .stderr_contains("no process name given");
}

#[cfg(unix)]
#[test]
fn test_no_process_found() {
    new_ucmd!()
        .arg("uu_killall_no_such_process")
        .fails()
        .code_is(1)
        .no_stdout()
        .stderr_is("uu_killall_no_such_process: no process found\n");
}

#[cfg(unix)]
#[test]
fn test_quiet() {
    new_ucmd!()
        .args(&["-q", "uu_killall_no_such_process"])
        .fails()
        .code_is(1)
        .no_output();
}

#[cfg(unix)]
#[test]
fn test_list() {
    new_ucmd!()
        .arg("-l")
        .succeeds()
        .stdout_contains("HUP")
        .stdout_contains("KILL");
}

#[cfg(unix)]
#[test]
fn test_unknown_signal() {
    new_ucmd!()
        .args(&["-s", "NOSUCHSIG", "x"])
        .fails()
        .code_is(1)
        .stderr_contains("unknown signal");
}

/// Kills a process by a name nothing else on the system has: a symlink to
/// sleep with a unique name.
#[cfg(target_os = "linux")]
fn spawn_named(dir: &std::path::Path, name: &str) -> std::process::Child {
    let sleep = ["/usr/bin/sleep", "/bin/sleep"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
        .expect("sleep");
    let link = dir.join(name);
    std::os::unix::fs::symlink(sleep, &link).unwrap();
    let child = std::process::Command::new(&link).arg("30").spawn().unwrap();
    // Let it reach exec.
    std::thread::sleep(std::time::Duration::from_millis(200));
    child
}

#[cfg(target_os = "linux")]
#[test]
fn test_kill_by_name_signal_and_wait() {
    use std::os::unix::process::ExitStatusExt;
    let dir = std::env::temp_dir().join(format!("uu_killall_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let mut child = spawn_named(&dir, "uukillallT1");
    new_ucmd!()
        .args(&["-v", "-w", "-HUP", "uukillallT1"])
        .succeeds()
        .stderr_contains("Killed uukillallT1(")
        .stderr_contains("with signal 1");
    assert_eq!(child.wait().unwrap().signal(), Some(1));

    let mut child = spawn_named(&dir, "UUKillallT2");
    new_ucmd!()
        .args(&["-I", "-s", "KILL", "uukillallt2"])
        .succeeds()
        .no_output();
    assert_eq!(child.wait().unwrap().signal(), Some(9));

    let mut child = spawn_named(&dir, "uukillallT3");
    new_ucmd!()
        .args(&["-r", "^uukillall.3$", "uu_killall_absent"])
        .fails()
        .code_is(1)
        .stderr_is("uu_killall_absent: no process found\n");
    assert_eq!(child.wait().unwrap().signal(), Some(15));

    std::fs::remove_dir_all(&dir).unwrap();
}
