use std::collections::HashMap;
use std::{env, time};

use anyhow::{Context, Result};
use inputd::ProducerHandle;
use rehid::report_desc::ReportTy;
use rehid::report_handler::ReportHandler;
use xhcid_interface::PortId;

use crate::device::profiles::xbox360;
use crate::device::{interface, report_reader};

mod device;
mod input;
mod leds;

/// One `[len u16 LE][data]` record, `None` at end of input.
fn read_record(input: &mut impl std::io::Read) -> Result<Option<Vec<u8>>> {
    let mut len = [0u8; 2];
    match input.read_exact(&mut len) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    let mut data = vec![0u8; usize::from(u16::from_le_bytes(len))];
    input.read_exact(&mut data)?;
    Ok(Some(data))
}

/// `usbhidd --stream <name>`: a HID device that is not on USB (Bluetooth
/// LE HID through rk3399-btd). Standard input carries records: the report
/// descriptor, then input reports (with the report ID first when the
/// descriptor uses IDs). Exits at end of input (the device went away).
fn stream_main(name: &str) -> Result<()> {
    let log_name = format!(
        "stream_{}_hid",
        name.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>()
    );
    common::setup_logging(
        "usb",
        "usbhid",
        &log_name,
        common::output_level(),
        common::file_level(),
    );
    let mut input = std::io::stdin().lock();
    let report_desc = read_record(&mut input)?.context("no report descriptor")?;
    let mut handler = ReportHandler::new(&report_desc)
        .map_err(|err| anyhow::anyhow!("failed to parse report descriptor: {err:?}"))?;
    let report_collections = input::collect_report_collections(&handler);
    let mut display = ProducerHandle::new().context("Failed to open input socket")?;
    log::info!(
        "HID stream {name:?}: report descriptor {} bytes",
        report_desc.len()
    );

    let mut left_shift = false;
    let mut right_shift = false;
    let mut last_mouse_pos = (0, 0);
    let mut last_buttons = [false, false, false];
    let mut gamepad_state = HashMap::new();
    // No control channel here for the LED report.
    let mut caps_lock = false;
    while let Some(report) = read_record(&mut input)? {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            input::process_report(
                &mut handler,
                &report,
                &report_collections,
                &mut display,
                &mut left_shift,
                &mut right_shift,
                &mut last_mouse_pos,
                &mut last_buttons,
                &mut gamepad_state,
                &mut caps_lock,
            )
        }));
        if result.is_err() {
            log::warn!("HID stream {name:?}: ignoring malformed report {report:02x?}");
        }
    }
    log::info!("HID stream {name:?} ended");
    Ok(())
}

fn disconnected(err: &anyhow::Error) -> bool {
    err.root_cause()
        .downcast_ref::<std::io::Error>()
        .is_some_and(|cause| cause.raw_os_error() == Some(syscall::ENODEV))
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    if env::args().nth(1).as_deref() == Some("--stream") {
        let name = env::args().nth(2).unwrap_or_else(|| "stream".to_string());
        return stream_main(&name);
    }

    const USAGE: &str = "usbhidd <scheme> <port> <interface>";

    let scheme = args.next().expect(USAGE);
    let port = args
        .next()
        .expect(USAGE)
        .parse::<PortId>()
        .expect("Expected port ID");
    let interface_num = args
        .next()
        .expect(USAGE)
        .parse::<u8>()
        .expect("Expected integer as input of interface");
    let mut report_desc_override = None;
    let override_name_opt = args.next();
    if let Some(override_name) = &override_name_opt {
        for (name, bytes) in xbox360::OVERRIDES.iter() {
            if name == override_name {
                report_desc_override = Some(bytes.to_vec());
                break;
            }
        }
    }

    let name = format!("{}_{}_{}_hid", scheme, port, interface_num);
    common::setup_logging(
        "usb",
        "usbhid",
        &name,
        common::output_level(),
        common::file_level(),
    );

    log::info!(
        "USB HID driver spawned with scheme `{}`, port {}, interface {}",
        scheme,
        port,
        interface_num
    );

    let (handle, desc) = interface::open(scheme, port)?;
    let (conf_desc, (if_desc, endp_int_in_opt, endp_int_out_opt, hid_desc_opt)) =
        interface::select(&desc, interface_num)?;
    interface::configure(&handle, &conf_desc, &if_desc, interface_num)?;

    let report_desc_bytes = if let Some(hid_desc) = hid_desc_opt {
        interface::get_report_descriptor(&handle, interface_num, hid_desc)?
    } else {
        report_desc_override.expect("failed to find report descriptor")
    };

    let mut handler =
        ReportHandler::new(&report_desc_bytes).expect("failed to parse report descriptor");

    let report_len = report_reader::report_len(endp_int_in_opt, &handler);

    let report_collections = input::collect_report_collections(&handler);

    let mut display = ProducerHandle::new().context("Failed to open input socket")?;

    xbox360::initialize_led(&handle, &override_name_opt, endp_int_out_opt);

    let mut endpoint_opt = match endp_int_in_opt {
        Some((endp_num, _endp_desc)) => match handle.open_endpoint(endp_num as u8) {
            Ok(ok) => Some(ok),
            Err(err) => {
                log::warn!("failed to open endpoint {endp_num}: {err}");
                None
            }
        },
        None => None,
    };

    let mut report_buffer = vec![0u8; report_len];
    let report_ty = ReportTy::Input;
    let report_id = 0;

    let mut left_shift = false;
    let mut right_shift = false;
    let mut last_mouse_pos = (0, 0);
    let mut last_buttons = [false, false, false];
    let mut gamepad_state = HashMap::new();
    let leds = leds::Leds::find(&handler);
    // A newly enumerated keyboard can join an existing input session.
    // Keep local toggles as the fallback for an older inputd.
    let snapshot = leds.as_ref().and_then(|_| display.caps_lock().ok());
    let mut caps_lock = snapshot.unwrap_or(false);
    if let Some(leds) = leds.as_ref() {
        let report = leds.report(caps_lock);
        match device::requests::set_report(&handle, ReportTy::Output, leds.report_id(), u16::from(interface_num), &report) {
            Ok(()) => log::info!("keyboard LEDs: output report {report:02x?} accepted"),
            Err(err) => log::warn!("keyboard LEDs: output report {report:02x?} refused: {err}"),
        }
    }
    let mut led_caps_lock = caps_lock;
    loop {
        let timer = time::Instant::now();
        if let Err(err) = report_reader::read(
            &timer,
            &mut endpoint_opt,
            &handle,
            report_ty,
            report_id,
            interface_num,
            &mut report_buffer,
        ) {
            // An in-flight interrupt read can complete with ENODEV on
            // detach or after the host has reset its transfer rings.
            if disconnected(&err) {
                log::info!("USB HID device detached");
                return Ok(());
            }
            return Err(err);
        }

        input::process_report(
            &mut handler,
            &report_buffer,
            &report_collections,
            &mut display,
            &mut left_shift,
            &mut right_shift,
            &mut last_mouse_pos,
            &mut last_buttons,
            &mut gamepad_state,
            &mut caps_lock,
        );
        if snapshot.is_some() {
            caps_lock = display.caps_lock().unwrap_or(caps_lock);
        }
        if let Some(leds) = leds.as_ref().filter(|_| caps_lock != led_caps_lock) {
            led_caps_lock = caps_lock;
            let report = leds.report(caps_lock);
            match device::requests::set_report(&handle, ReportTy::Output, leds.report_id(), u16::from(interface_num), &report) {
                Ok(()) => log::debug!("Caps Lock LED {}", if caps_lock { "on" } else { "off" }),
                Err(err) => log::warn!("cannot set the keyboard LEDs: {err}"),
            }
        }

        // log::trace!("took {}ms", timer.elapsed().as_millis())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn report_read_requires_an_actual_device_removal() {
        for errno in [syscall::ENODEV, syscall::EBADF, syscall::EIO] {
            let err = anyhow::Error::from(std::io::Error::from_raw_os_error(errno))
                .context("read endpoint")
                .context("failed to get report");
            assert_eq!(disconnected(&err), errno == syscall::ENODEV);
        }
        assert!(!disconnected(&anyhow::anyhow!("No such device")));
    }
}
