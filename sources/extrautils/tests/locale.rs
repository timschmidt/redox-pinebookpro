extern crate assert_cmd;

use assert_cmd::Command;

fn locale(env: &[(&str, &str)], args: &[&str]) -> Command {
    let mut cmd = Command::cargo_bin("locale").unwrap();
    cmd.env_clear().envs(env.iter().copied()).args(args);
    cmd
}

#[test]
fn names_from_the_environment() {
    locale(&[("LANG", "C"), ("LC_TIME", "POSIX")], &[])
        .assert()
        .success()
        .stdout(
            "LANG=C\nLC_CTYPE=\"C\"\nLC_NUMERIC=\"C\"\nLC_TIME=POSIX\nLC_COLLATE=\"C\"\n\
             LC_MONETARY=\"C\"\nLC_MESSAGES=\"C\"\nLC_ALL=\n",
        );
    locale(&[("LC_ALL", "C"), ("LC_TIME", "POSIX")], &[])
        .assert()
        .success()
        .stdout(
            "LANG=\nLC_CTYPE=\"C\"\nLC_NUMERIC=\"C\"\nLC_TIME=\"C\"\nLC_COLLATE=\"C\"\n\
             LC_MONETARY=\"C\"\nLC_MESSAGES=\"C\"\nLC_ALL=C\n",
        );
}

#[test]
fn keywords_of_the_c_locale() {
    locale(&[], &["-k", "decimal_point", "grouping", "frac_digits"])
        .assert()
        .success()
        .stdout("decimal_point=\".\"\ngrouping=-1\nfrac_digits=-1\n");
    locale(&[], &["abday", "am_pm", "d_fmt"])
        .assert()
        .success()
        .stdout("Sun;Mon;Tue;Wed;Thu;Fri;Sat\nAM;PM\n%m/%d/%y\n");
    locale(&[], &["-ck", "LC_MESSAGES"])
        .assert()
        .success()
        .stdout("LC_MESSAGES\nyesexpr=\"^[yY]\"\nnoexpr=\"^[nN]\"\nyesstr=\"\"\nnostr=\"\"\n");
}

#[test]
fn unknown_name() {
    locale(&[], &["nonsense"])
        .assert()
        .code(1)
        .stderr("locale: unknown name \"nonsense\"\n");
}

#[test]
fn builtin_locales() {
    let out = locale(&[("LOCPATH", "/nonexistent")], &["-a"]).output().unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "C\nC.UTF-8\nPOSIX\n");
}
