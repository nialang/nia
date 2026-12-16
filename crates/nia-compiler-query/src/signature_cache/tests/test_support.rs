fn temp_dir(name: &str) -> nia_test_support::TestDir {
    nia_test_support::test_dir(&format!("signature-cache-{name}"))
}
