use super::*;

#[test]
fn embedded_icon_has_valid_argb_size() {
    let icon = load_icon().unwrap();
    assert!(icon.width > 0 && icon.height > 0);
    assert_eq!(icon.data.len(), (icon.width * icon.height * 4) as usize);
}
