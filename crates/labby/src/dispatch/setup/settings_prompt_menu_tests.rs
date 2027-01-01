use super::*;

#[test]
fn the_prompt_menu_takes_only_entries_that_name_something() {
    let field = settings_fields()
        .into_iter()
        .find(|field| field.key == "gateway.prompt_menu")
        .expect("prompt menu setting");
    assert_eq!(field.apply_mode, SettingsApplyMode::Immediate);
    let check = |entries: &[String]| validate_string_list_field(&field, entries);
    let entry = |text: &str| text.to_owned();
    assert!(check(&[entry("skill:review-pr"), entry("snippet:weekly")]).is_ok());
    assert!(check(&[entry("review-pr")]).is_err());
    assert!(check(&vec![entry("skill:review-pr"); 51]).is_err());
}
