slint::slint! {
    #[edition = "1.19"]
    import { ProjectText } from "ui/dialogs_project.slint";
    export component TextProbe inherits Window {
        in property <int> kind;
        in property <int> count;
        out property <string> choice: ProjectText.choice-label(kind, count);
        out property <string> banner: ProjectText.banner-text(kind, "clip.mp4");
        out property <string> notice: ProjectText.notice-text(kind, 3);
    }
}

#[test]
fn every_prompt_banner_and_notice_kind_has_text() {
    i_slint_backend_testing::init_no_event_loop();
    let probe = TextProbe::new().unwrap();
    for kind in 0..5 {
        probe.set_kind(kind);
        probe.set_count(3);
        assert!(!probe.get_choice().is_empty(), "choice {kind}");
    }
    for kind in 0..2 {
        probe.set_kind(kind);
        let text = probe.get_banner();
        assert!(text.contains("clip.mp4"), "banner {kind}: {text}");
    }
    for kind in 0..3 {
        probe.set_kind(kind);
        assert!(!probe.get_notice().is_empty(), "notice {kind}");
    }
    probe.set_kind(2);
    probe.set_count(4);
    assert_eq!(probe.get_choice(), "Open 4 files as subsequent segments");
    probe.set_kind(3);
    probe.set_count(2);
    assert_eq!(probe.get_choice(), "Add 2 files as subsequent segments");
}
