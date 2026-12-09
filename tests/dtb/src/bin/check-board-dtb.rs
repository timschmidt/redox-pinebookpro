fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("usage: check-board-dtb PATH")?;
    let data = std::fs::read(path)?;
    let report = pinebookpro_dtb_tests::check_board(&data)?;
    println!("PASS {report}");
    Ok(())
}
