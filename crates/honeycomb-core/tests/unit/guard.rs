use crate::{EmergencyShortcut, PresentationResult, guard as protocol};

#[test]
fn continuous_presentations_require_a_valid_shortcut() -> std::io::Result<()> {
    for make in [EmergencyShortcut::CtrlShift, EmergencyShortcut::CtrlAlt] {
        for n in 1..=11 {
            let key = Some(make(n));
            let code = protocol::shortcut_code(key)?;
            assert_eq!(protocol::shortcut(code, u32::MAX)?, key);
        }
        for n in [0, 12, 255] {
            assert!(protocol::shortcut_code(Some(make(n))).is_err());
        }
    }
    assert!(protocol::shortcut(0, u32::MAX).is_err());
    assert_eq!(protocol::shortcut(0, 1)?, None);
    Ok(())
}

#[test]
fn a_crashed_guard_cannot_report_a_normal_return() -> std::io::Result<()> {
    for reason in [
        PresentationResult::Dismissed,
        PresentationResult::EmergencyReturn,
        PresentationResult::TimedOut,
        PresentationResult::Exited,
    ] {
        assert_eq!(
            protocol::outcome(protocol::exit_code(reason).into())?,
            reason
        );
    }
    for code in [0, 1, 0xc000_0005, u32::MAX] {
        assert!(protocol::outcome(code).is_err());
    }
    Ok(())
}
