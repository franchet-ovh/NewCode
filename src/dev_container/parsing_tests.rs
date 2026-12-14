use super::strip_json_comments;

#[test]
fn strips_comments_without_changing_urls() {
    assert_eq!(
        strip_json_comments("{ // note\n \"url\": \"https://example.test\" }"),
        "{ \n \"url\": \"https://example.test\" }"
    );
}
