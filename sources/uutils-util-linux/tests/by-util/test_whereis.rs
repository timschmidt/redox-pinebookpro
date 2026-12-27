// This file is part of the uutils util-linux package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

use uutests::new_ucmd;

#[test]
fn test_no_args() {
    new_ucmd!().fails().code_is(1);
}

#[test]
fn test_custom_dirs() {
    let ts = uutests::util::TestScenario::new(uutests::util_name!());
    let at = &ts.fixtures;
    at.mkdir("bin");
    at.mkdir("man");
    at.touch("bin/tool");
    at.touch("bin/toolbox");
    at.touch("man/tool.1.gz");
    at.touch("man/toolbox.1");
    let bin = at.plus_as_string("bin");
    let man = at.plus_as_string("man");
    ts.ucmd()
        .args(&["-B", &bin, "-M", &man, "-f", "tool"])
        .succeeds()
        .stdout_is(format!("tool: {bin}/tool {man}/tool.1.gz\n"));
    ts.ucmd()
        .args(&["-b", "-B", &bin, "-f", "tool", "nothere"])
        .succeeds()
        .stdout_is(format!("tool: {bin}/tool\nnothere:\n"));
    ts.ucmd()
        .args(&["-m", "-M", &man, "-f", "/some/dir/toolbox"])
        .succeeds()
        .stdout_is(format!("toolbox: {man}/toolbox.1\n"));
}
