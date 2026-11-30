//! Signature matching (PLAN §3.6). **Owner: Agent B.**
//!
//! VID and PID must match (case-insensitive hex). If both sides have a serial, it must match
//! too. If several connected devices share VID/PID and have no serial, compare the product name.
//! If still ambiguous, take the first and report the ambiguity.

use crate::core::types::DeviceSignature;

fn eq_text(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// A serial that carries information (blank serials count as absent).
fn serial_of(sig: &DeviceSignature) -> Option<&str> {
    sig.serial
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn name_of(sig: &DeviceSignature) -> Option<&str> {
    sig.name.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// Does `candidate` (a connected device) satisfy `wanted` (a stored signature)?
///
/// VID and PID must be equal (case-insensitive). The serial must be equal too, but only when
/// both sides have one. The product name is deliberately **not** part of this test: it comes
/// from different sources (HID product string, registry OEM name, WinMM driver name) and is only
/// used by [`find`] to tell identical twins apart.
pub fn matches(wanted: &DeviceSignature, candidate: &DeviceSignature) -> bool {
    if !eq_text(&wanted.vid, &candidate.vid) || !eq_text(&wanted.pid, &candidate.pid) {
        return false;
    }
    match (serial_of(wanted), serial_of(candidate)) {
        (Some(a), Some(b)) => eq_text(a, b),
        _ => true,
    }
}

/// Pick the connected device that `wanted` refers to. `None` if absent.
/// The bool is `true` when more than one candidate matched equally well (show a UI warning).
///
/// Narrowing order when several candidates pass [`matches`]:
/// 1. if `wanted` has a serial, candidates that carry an (equal) serial beat serial-less ones;
/// 2. candidates whose name equals `wanted`'s name (case-insensitive) beat the others;
/// 3. if more than one is left, the first is returned with the ambiguity flag set.
pub fn find<'a>(
    wanted: &DeviceSignature,
    connected: &'a [DeviceSignature],
) -> Option<(&'a DeviceSignature, bool)> {
    let mut pool: Vec<&DeviceSignature> = connected.iter().filter(|c| matches(wanted, c)).collect();

    if pool.len() > 1 && serial_of(wanted).is_some() {
        let with_serial: Vec<_> = pool
            .iter()
            .copied()
            .filter(|c| serial_of(c).is_some())
            .collect();
        if !with_serial.is_empty() {
            pool = with_serial;
        }
    }

    if pool.len() > 1
        && let Some(want_name) = name_of(wanted)
    {
        let same_name: Vec<_> = pool
            .iter()
            .copied()
            .filter(|c| name_of(c).is_some_and(|n| eq_text(n, want_name)))
            .collect();
        if !same_name.is_empty() {
            pool = same_name;
        }
    }

    let first = *pool.first()?;
    Some((first, pool.len() > 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(vid: &str, pid: &str, name: Option<&str>, serial: Option<&str>) -> DeviceSignature {
        DeviceSignature {
            vid: vid.into(),
            pid: pid.into(),
            name: name.map(Into::into),
            serial: serial.map(Into::into),
        }
    }

    fn base() -> DeviceSignature {
        sig("1FC9", "8253", Some("Ascher F28-SC"), None)
    }

    // ---- matches

    #[test]
    fn matches_same_vid_pid() {
        assert!(matches(&base(), &base()));
    }

    #[test]
    fn matches_is_case_insensitive_on_hex() {
        let wanted = sig("1fc9", "82aB", None, None);
        let cand = sig("1FC9", "82AB", None, None);
        assert!(matches(&wanted, &cand));
        assert!(matches(&cand, &wanted));
    }

    #[test]
    fn matches_ignores_surrounding_whitespace() {
        let wanted = sig(" 1FC9 ", "8253", None, None);
        assert!(matches(&wanted, &base()));
    }

    #[test]
    fn different_vid_or_pid_never_matches() {
        assert!(!matches(&base(), &sig("1FCA", "8253", None, None)));
        assert!(!matches(&base(), &sig("1FC9", "8254", None, None)));
        assert!(!matches(&base(), &sig("0000", "0000", None, None)));
    }

    #[test]
    fn name_is_not_part_of_matches() {
        let other_name = sig("1FC9", "8253", Some("Something else"), None);
        assert!(matches(&base(), &other_name));
        let no_name = sig("1FC9", "8253", None, None);
        assert!(matches(&base(), &no_name));
        assert!(matches(&no_name, &base()));
    }

    #[test]
    fn serials_must_match_when_both_present() {
        let a = sig("1FC9", "8253", None, Some("A1"));
        let b = sig("1FC9", "8253", None, Some("B2"));
        assert!(matches(&a, &a));
        assert!(!matches(&a, &b));
        assert!(!matches(&b, &a));
    }

    #[test]
    fn serial_comparison_is_case_insensitive() {
        let a = sig("1FC9", "8253", None, Some("abc123"));
        let b = sig("1FC9", "8253", None, Some("ABC123"));
        assert!(matches(&a, &b));
    }

    #[test]
    fn serial_on_one_side_only_still_matches() {
        let with = sig("1FC9", "8253", None, Some("A1"));
        let without = sig("1FC9", "8253", None, None);
        assert!(matches(&with, &without));
        assert!(matches(&without, &with));
    }

    #[test]
    fn blank_serial_counts_as_absent() {
        let blank = sig("1FC9", "8253", None, Some("  "));
        let real = sig("1FC9", "8253", None, Some("A1"));
        assert!(matches(&blank, &real));
        assert!(matches(&real, &blank));
    }

    // ---- find

    #[test]
    fn find_in_empty_list_is_none() {
        assert!(find(&base(), &[]).is_none());
    }

    #[test]
    fn find_absent_device_is_none() {
        let connected = [sig("046D", "C294", Some("Other"), None)];
        assert!(find(&base(), &connected).is_none());
    }

    #[test]
    fn find_single_match_is_unambiguous() {
        let connected = [sig("046D", "C294", None, None), base()];
        let (hit, ambiguous) = find(&base(), &connected).unwrap();
        assert_eq!(hit, &connected[1]);
        assert!(!ambiguous);
    }

    #[test]
    fn find_returns_reference_into_the_slice() {
        let connected = [base()];
        let (hit, _) = find(&base(), &connected).unwrap();
        assert!(std::ptr::eq(hit, &connected[0]));
    }

    #[test]
    fn find_twins_with_distinct_serials_picks_the_serial() {
        let a = sig("1FC9", "8253", Some("Rim"), Some("A1"));
        let b = sig("1FC9", "8253", Some("Rim"), Some("B2"));
        let connected = [a.clone(), b.clone()];

        let (hit, amb) = find(&b, &connected).unwrap();
        assert_eq!(hit, &b);
        assert!(!amb);

        let (hit, amb) = find(&a, &connected).unwrap();
        assert_eq!(hit, &a);
        assert!(!amb);
    }

    #[test]
    fn find_wanted_serial_missing_from_connected_twins_is_none() {
        let wanted = sig("1FC9", "8253", None, Some("C3"));
        let connected = [
            sig("1FC9", "8253", None, Some("A1")),
            sig("1FC9", "8253", None, Some("B2")),
        ];
        assert!(find(&wanted, &connected).is_none());
    }

    #[test]
    fn find_prefers_serial_carrying_candidate_over_serialless() {
        let wanted = sig("1FC9", "8253", None, Some("A1"));
        let serialless = sig("1FC9", "8253", None, None);
        let exact = sig("1FC9", "8253", None, Some("A1"));
        let connected = [serialless, exact.clone()];
        let (hit, amb) = find(&wanted, &connected).unwrap();
        assert_eq!(hit, &exact);
        assert!(!amb);
    }

    #[test]
    fn find_twins_without_serial_are_told_apart_by_name() {
        let left = sig("1FC9", "8253", Some("Rim Left"), None);
        let right = sig("1FC9", "8253", Some("Rim Right"), None);
        let connected = [left.clone(), right.clone()];

        let (hit, amb) = find(&right, &connected).unwrap();
        assert_eq!(hit, &right);
        assert!(!amb);

        let wanted = sig("1FC9", "8253", Some("  rim left "), None);
        let (hit, amb) = find(&wanted, &connected).unwrap();
        assert_eq!(hit, &left);
        assert!(!amb);
    }

    #[test]
    fn find_twins_with_same_name_are_ambiguous_and_first_wins() {
        let connected = [
            sig("1FC9", "8253", Some("Rim"), None),
            sig("1FC9", "8253", Some("Rim"), None),
        ];
        let wanted = sig("1FC9", "8253", Some("Rim"), None);
        let (hit, amb) = find(&wanted, &connected).unwrap();
        assert!(std::ptr::eq(hit, &connected[0]));
        assert!(amb);
    }

    #[test]
    fn find_twins_when_name_matches_none_is_ambiguous() {
        let connected = [
            sig("1FC9", "8253", Some("Rim Left"), None),
            sig("1FC9", "8253", Some("Rim Right"), None),
        ];
        let wanted = sig("1FC9", "8253", Some("Renamed"), None);
        let (hit, amb) = find(&wanted, &connected).unwrap();
        assert!(std::ptr::eq(hit, &connected[0]));
        assert!(amb);
    }

    #[test]
    fn find_twins_without_wanted_name_is_ambiguous() {
        let connected = [
            sig("1FC9", "8253", Some("Rim Left"), None),
            sig("1FC9", "8253", Some("Rim Right"), None),
        ];
        let wanted = sig("1FC9", "8253", None, None);
        let (hit, amb) = find(&wanted, &connected).unwrap();
        assert!(std::ptr::eq(hit, &connected[0]));
        assert!(amb);
    }

    #[test]
    fn find_wanted_without_serial_and_serial_twins_falls_back_to_name() {
        let a = sig("1FC9", "8253", Some("Rim Left"), Some("A1"));
        let b = sig("1FC9", "8253", Some("Rim Right"), Some("B2"));
        let connected = [a, b.clone()];
        let wanted = sig("1FC9", "8253", Some("Rim Right"), None);
        let (hit, amb) = find(&wanted, &connected).unwrap();
        assert_eq!(hit, &b);
        assert!(!amb);
    }

    #[test]
    fn find_serial_narrowing_then_name_narrowing() {
        let wanted = sig("1FC9", "8253", Some("Rim"), Some("A1"));
        let serialless = sig("1FC9", "8253", Some("Rim"), None);
        let dup1 = sig("1FC9", "8253", Some("Other"), Some("A1"));
        let dup2 = sig("1FC9", "8253", Some("Rim"), Some("A1"));
        let connected = [serialless, dup1, dup2];
        let (hit, amb) = find(&wanted, &connected).unwrap();
        assert!(std::ptr::eq(hit, &connected[2]));
        assert!(!amb);
    }

    #[test]
    fn find_ignores_vid_pid_case() {
        let wanted = sig("1fc9", "8253", None, None);
        let connected = [base()];
        assert!(find(&wanted, &connected).is_some());
    }
}
