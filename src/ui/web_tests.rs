use super::INDEX_HTML;

#[test]
fn status_renderers_do_not_parse_dynamic_html_or_event_attributes() {
    let (_, script) = INDEX_HTML.split_once("<script>").unwrap();
    for sink in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "setAttribute('on",
    ] {
        assert!(!script.contains(sink), "unexpected markup sink: {sink}");
    }
}
