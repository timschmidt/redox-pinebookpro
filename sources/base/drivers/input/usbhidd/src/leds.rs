//! Keyboard lock LEDs: the Caps Lock LED follows Caps Lock, which inputd
//! applies to letters. Synchronize at attachment and on keyboard reports.
//! Num Lock and Scroll Lock have no effect in Redox, so their LEDs stay off.
//!
//! The LED output report comes from the keyboard's report descriptor (LED
//! page 0x08: Num Lock 1, Caps Lock 2, Scroll Lock 3) and is sent with
//! SET_REPORT on the control pipe.

use rehid::hidreport::{Field, Report};
use rehid::report_handler::ReportHandler;

const USAGE_PAGE_LED: u16 = 0x08;
const LED_CAPS_LOCK: u16 = 0x02;

/// Keyboard usage of the Caps Lock key.
pub const KEY_CAPS_LOCK: u16 = 0x39;

pub struct Leds {
    report_id: Option<u8>,
    len: usize,
    caps_bit: usize,
}

impl Leds {
    /// The keyboard's Caps Lock LED, if its report descriptor has one.
    pub fn find(handler: &ReportHandler) -> Option<Self> {
        for report in handler.descriptor.output_reports() {
            for field in report.fields() {
                let Field::Variable(v) = field else { continue };
                if u16::from(v.usage.usage_page) == USAGE_PAGE_LED
                    && u16::from(v.usage.usage_id) == LED_CAPS_LOCK
                    && v.bits.len() == 1
                {
                    return Some(Self {
                        report_id: report.report_id().as_ref().map(u8::from),
                        len: report.size_in_bytes(),
                        caps_bit: v.bits.start,
                    });
                }
            }
        }
        None
    }

    pub fn report_id(&self) -> u8 {
        self.report_id.unwrap_or(0)
    }

    /// The output report for this Caps Lock state (the report ID, if any,
    /// in the first byte; field bit positions count it).
    pub fn report(&self, caps_lock: bool) -> Vec<u8> {
        let mut buf = vec![0u8; self.len.max(1)];
        if let Some(id) = self.report_id {
            buf[0] = id;
        }
        if caps_lock && self.caps_bit / 8 < buf.len() {
            buf[self.caps_bit / 8] |= 1 << (self.caps_bit % 8);
        }
        buf
    }
}
