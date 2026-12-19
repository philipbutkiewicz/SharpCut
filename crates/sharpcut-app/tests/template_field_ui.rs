// `slint!` output has no debug info, so this reads properties instead of ElementHandle.
use slint::ComponentHandle;
use slint::platform::{Key, WindowEvent};

slint::slint! {
    #[edition = "1.19"]
    import { TemplateField } from "../ui/controls/template-field.slint";
    import { TemplateIssueRow } from "../ui/state.slint";

    export { TemplateIssueRow }

    export component Harness inherits Window {
        in-out property <string> text <=> field.text;
        in property <[TemplateIssueRow]> issues;
        in property <[int]> issue-columns;
        out property <bool> field-focused: field.editing;
        public function focus-field() {
            field.grab-focus();
        }
        out property <bool> revert-visible: field.revert-visible;
        out property <string> first-line: issues.length > 0 ? field.issue-line(issues[0], 0) : "";
        out property <string> second-line: issues.length > 1 ? field.issue-line(issues[1], 1) : "";
        field := TemplateField {
            issue-columns: root.issue-columns;
            revert => {
                self.text = self.default-text;
            }
            default-text: "${NAME}";
            issues: root.issues;
        }
    }
}

fn harness() -> Harness {
    i_slint_backend_testing::init_no_event_loop();
    let win = Harness::new().unwrap();
    win.show().unwrap();
    win
}

fn issue(text: &str, start: i32, end: i32) -> TemplateIssueRow {
    TemplateIssueRow {
        text: text.into(),
        start,
        end,
    }
}

#[test]
fn template_field_shows_issue_text_and_revert() {
    let win = harness();
    win.set_text("${NAME}".into());
    win.set_issues(
        std::rc::Rc::new(slint::VecModel::from(vec![
            issue("unknown variable", 4, 9),
            issue("unclosed brace", 12, 13),
        ]))
        .into(),
    );
    assert!(win.get_revert_visible(), "issues present");
    assert_eq!(win.get_first_line(), "Column 5: unknown variable");
    assert_eq!(win.get_second_line(), "Column 13: unclosed brace");

    win.set_issues(Default::default());
    win.set_text("${NAME}-x".into());
    assert!(win.get_revert_visible(), "text differs from default");
}

#[test]
fn revert_hidden_for_default_valid_template() {
    let win = harness();
    win.set_text("${NAME}".into());
    assert!(!win.get_revert_visible());
}

#[test]
fn issue_column_counts_characters_not_bytes() {
    let template = "録画-${FOO";
    let start = template.find('$').unwrap();
    let column = sharpcut_app::message_text::template_column(template, start);
    assert_eq!(column, 4);

    let win = harness();
    win.set_issues(
        std::rc::Rc::new(slint::VecModel::from(vec![issue(
            "unclosed brace",
            start as i32,
            template.len() as i32,
        )]))
        .into(),
    );
    win.set_issue_columns(std::rc::Rc::new(slint::VecModel::from(vec![column])).into());
    assert_eq!(win.get_first_line(), "Column 4: unclosed brace");
}

fn press(win: &Harness, key: impl Into<slint::SharedString>) {
    let text = key.into();
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

#[test]
fn keyboard_revert_returns_focus_to_the_field() {
    let win = harness();
    win.set_text("changed".into());
    win.invoke_focus_field();
    press(&win, Key::Tab);
    assert!(!win.get_field_focused(), "Tab moves to Revert");
    press(&win, Key::Return);
    assert_eq!(win.get_text(), "${NAME}");
    assert!(win.get_field_focused());
}
