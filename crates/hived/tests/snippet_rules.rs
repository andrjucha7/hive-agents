//! M6 S7a: snippet rules without the daemon: variables, slash, folder, render.

use hived::snippets::{
    CreateSnippetRequest, Rendered, Snippet, SnippetError, SnippetKind, Variable, normalize, render,
};
use std::collections::HashMap;

fn var(name: &str, default: Option<&str>) -> Variable {
    Variable {
        name: name.into(),
        default: default.map(Into::into),
        description: None,
    }
}

fn prompt(content: &str, variables: Vec<Variable>) -> CreateSnippetRequest {
    CreateSnippetRequest {
        name: "n".into(),
        content: content.into(),
        variables,
        ..Default::default()
    }
}

#[test]
fn placeholders_must_match_declared_variables() {
    assert!(normalize(prompt("hi {{ who }}", vec![var("who", None)])).is_ok());
    let unknown = normalize(prompt("hi {{who}}", vec![])).unwrap_err();
    assert!(matches!(unknown, SnippetError::Invalid(m) if m.contains("who")));
    let unused = normalize(prompt("hi", vec![var("who", None)])).unwrap_err();
    assert!(matches!(unused, SnippetError::Invalid(m) if m.contains("not used")));
    let twice = normalize(prompt("{{a}}", vec![var("a", None), var("a", None)]));
    assert!(twice.is_err());
    let seq = CreateSnippetRequest {
        kind: SnippetKind::Sequence,
        steps: vec!["one {{x}}".into()],
        ..prompt("", vec![var("x", None)])
    };
    assert!(normalize(seq).is_ok());
}

#[test]
fn normalize_checks_slash_folder_and_kind() {
    let with = |f: fn(&mut CreateSnippetRequest)| {
        let mut r = prompt("x", vec![]);
        f(&mut r);
        normalize(r)
    };
    assert!(with(|r| r.slash = Some("Fix It".into())).is_err());
    assert_eq!(with(|r| r.slash = Some(" ".into())).unwrap().slash, None);
    assert_eq!(with(|r| r.folder = "/a/b/".into()).unwrap().folder, "a/b");
    assert!(with(|r| r.folder = "a//b".into()).is_err());
    assert!(with(|r| r.kind = SnippetKind::Sequence).is_err());
    assert!(with(|r| r.steps = vec!["s".into()]).is_err());
}

#[test]
fn render_fills_values_then_defaults_and_lists_missing() {
    let s = Snippet {
        id: "i".into(),
        name: "n".into(),
        kind: SnippetKind::Sequence,
        folder: String::new(),
        favorite: false,
        slash: None,
        shortcut: None,
        tags: vec![],
        content: "{{a}}-{{b}}".into(),
        steps: vec!["step {{ c }}".into()],
        variables: vec![var("a", None), var("b", Some("B")), var("c", None)],
        created_at: 0,
        updated_at: 0,
    };
    let vals = HashMap::from([
        ("a".to_string(), "A".to_string()),
        ("c".to_string(), "C".to_string()),
    ]);
    assert_eq!(
        render(&s, &vals).unwrap(),
        Rendered {
            content: "A-B".into(),
            steps: vec!["step C".into()]
        }
    );
    assert_eq!(
        render(&s, &HashMap::new()).unwrap_err(),
        vec!["a".to_string(), "c".to_string()]
    );
}
