use super::*;
#[test]
fn identity_uses_process_start_time_and_descendants_are_scoped() {
    let pid = std::process::id() as i32;
    assert!(identity(pid).is_some());
    assert!(identity(-1).is_none());
    assert!(!descendants(pid).contains(&pid));
}
