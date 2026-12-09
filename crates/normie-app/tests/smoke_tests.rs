use normie_app::smoke;

#[test]
fn rune_headless_smoke_suite_passes() {
    smoke::run_smoke_suite().expect("rune-headless smoke suite should pass");
}
