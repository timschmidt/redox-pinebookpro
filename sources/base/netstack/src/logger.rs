use redox_log::{OutputBuilder, RedoxLogger};

pub fn init_logger(process_name: &str) {
    let mut logger = RedoxLogger::new()
        .with_output(
            OutputBuilder::stdout()
                .with_ansi_escape_codes()
                .flush_on_newline(true)
                .with_filter(log::LevelFilter::Warn)
                .build(),
        )
        .with_process_name(process_name.into());

    // Also keep info messages (adapters coming and going) in
    // /scheme/logging/net/stack/netstack.log, opened before netstack
    // moves to its null namespace.
    #[cfg(target_os = "redox")]
    match OutputBuilder::in_redox_logging_scheme("net", "stack", "netstack.log") {
        Ok(b) => {
            logger = logger.with_output(
                b.with_filter(log::LevelFilter::Info)
                    .flush_on_newline(true)
                    .build(),
            )
        }
        Err(error) => eprintln!("{process_name}: cannot create netstack.log: {error}"),
    }

    if logger.enable().is_err() {
        eprintln!("{process_name}: Failed to init logger")
    }
}
