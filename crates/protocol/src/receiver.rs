use crate::{DeviceIndex, ShortReport, report::REPORT_ID_SHORT};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Online,
    Offline,
}

pub fn link_change(report: &ShortReport) -> Option<(DeviceIndex, Link)> {
    let &[REPORT_ID_SHORT, slot @ 1..=6, event, protocol, flags, _, _] = report.as_bytes() else {
        return None;
    };
    let link = match (event, protocol) {
        (0x40, 0x02) => Link::Offline, // Unpaired
        (0x41, 1..) if flags & 0x40 != 0 => Link::Offline,
        (0x41, 1..) => Link::Online,
        _ => return None,
    };
    Some((DeviceIndex(slot), link))
}

// HID++ 1.0 receiver register 00 holds three bytes of notification flags.
pub const READ_FLAGS: [u8; 7] = [REPORT_ID_SHORT, 0xff, 0x81, 0, 0, 0, 0];

pub fn enable_wireless(reply: &ShortReport) -> Option<[u8; 7]> {
    let &[REPORT_ID_SHORT, 0xff, 0x81, 0, high, mid, low] = reply.as_bytes() else {
        return None;
    };
    (mid & 1 == 0).then_some([REPORT_ID_SHORT, 0xff, 0x80, 0, high, mid | 1, low])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: [u8; 7]) -> Option<(DeviceIndex, Link)> {
        link_change(&ShortReport::from_bytes(&bytes)?)
    }

    #[test]
    fn bolt_and_unifying_link_state_is_scoped_to_a_valid_slot() {
        assert_eq!(
            decode([0x10, 2, 0x41, 0x10, 0x22, 0, 0]),
            Some((DeviceIndex(2), Link::Online))
        );
        assert_eq!(
            decode([0x10, 6, 0x41, 4, 0x62, 0, 0]),
            Some((DeviceIndex(6), Link::Offline))
        );
        assert_eq!(
            decode([0x10, 1, 0x40, 2, 0, 0, 0]),
            Some((DeviceIndex(1), Link::Offline))
        );
        for index in [0, 7, 0xff] {
            assert_eq!(decode([0x10, index, 0x41, 4, 2, 0, 0]), None);
        }
        assert_eq!(decode([0x10, 1, 0x41, 0, 2, 0, 0]), None);
        assert_eq!(decode([0x10, 1, 0x8f, 0x41, 0, 0, 0]), None);
    }
}
