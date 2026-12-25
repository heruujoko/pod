//! Design section 2.2: `domain` and `service` stay free of transports, clients, and generated code.

use proc_macro2::{TokenStream, TokenTree};
use std::{collections::BTreeSet, fs, path::Path};

const FORBIDDEN: [&str; 9] = [
    "axum",
    "tonic",
    "reqwest",
    "sqlx",
    "redis",
    "generated",
    "controllers",
    "externals",
    "persistence",
];

/// Collect every identifier. Parsing into tokens ignores comments and string contents, and finds
/// a name however the import is written.
fn identifiers(tokens: TokenStream, found: &mut BTreeSet<String>) {
    for token in tokens {
        match token {
            TokenTree::Group(group) => identifiers(group.stream(), found),
            TokenTree::Ident(ident) => {
                found.insert(ident.to_string().trim_start_matches("r#").to_owned());
            }
            _ => {}
        }
    }
}

fn roots(tokens: TokenStream, found: &mut BTreeSet<String>) {
    let tokens: Vec<_> = tokens.into_iter().collect();
    for (i, token) in tokens.iter().enumerate() {
        if let TokenTree::Group(group) = token {
            roots(group.stream(), found);
        }
        let TokenTree::Ident(ident) = token else {
            continue;
        };
        let is_root = ident == "crate"
            || (ident == "super"
                && i >= 3
                && matches!(&tokens[i - 1], TokenTree::Punct(p) if p.as_char() == ':')
                && matches!(&tokens[i - 2], TokenTree::Punct(p) if p.as_char() == ':')
                && matches!(&tokens[i - 3], TokenTree::Ident(id) if id == "super"));
        if !is_root
            || !matches!(tokens.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == ':')
            || !matches!(tokens.get(i + 2), Some(TokenTree::Punct(p)) if p.as_char() == ':')
        {
            continue;
        }
        match tokens.get(i + 3) {
            Some(TokenTree::Ident(id)) => {
                found.insert(id.to_string());
            }
            Some(TokenTree::Group(group)) => {
                let mut start = true;
                for item in group.stream() {
                    match item {
                        TokenTree::Ident(id) if start => {
                            found.insert(id.to_string());
                            start = false;
                        }
                        TokenTree::Punct(p) if p.as_char() == ',' => start = true,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

fn violations(source: &str, layer: &str) -> Vec<String> {
    let mut found = BTreeSet::new();
    let tokens: TokenStream = source.parse().unwrap();
    identifiers(tokens.clone(), &mut found);
    let mut bad: BTreeSet<String> = FORBIDDEN
        .into_iter()
        .filter(|name| found.contains(*name))
        .map(str::to_owned)
        .collect();
    let mut modules = BTreeSet::new();
    roots(tokens, &mut modules);
    bad.extend(
        modules
            .into_iter()
            .filter(|name| name != "domain" && !(layer == "service" && name == "service")),
    );
    bad.into_iter().collect()
}

fn check(dir: &Path, layer: &str) -> usize {
    let mut checked = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            checked += check(&path, layer);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let violations = violations(&fs::read_to_string(&path).unwrap(), layer);
            assert!(
                violations.is_empty(),
                "{} uses {violations:?}; reach it through a port trait in `domain` instead",
                path.display()
            );
            checked += 1;
        }
    }
    checked
}

#[test]
fn domain_and_service_do_not_depend_on_outer_layers() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for layer in ["domain", "service"] {
        assert!(
            check(&src.join(layer), layer) > 0,
            "no sources found in {layer}"
        );
    }
}

#[test]
fn every_import_style_is_detected() {
    for source in [
        "use tonic::Status;",
        "use crate::{domain::Echo, generated as proto};",
        "fn f() { let _ = ::tonic::Code::Ok; }",
        "vec![crate::generated::api::echo::EchoRequest::default()]",
    ] {
        assert_eq!(violations(source, "domain").len(), 1, "{source}");
    }
    assert!(violations(
        "// tonic\n/// axum\nconst A: &str = \"generated\";",
        "domain"
    )
    .is_empty());
}

#[test]
fn outer_crate_modules_are_detected_in_all_path_forms() {
    for source in [
        "use crate::transport::App;",
        "use crate::{domain::Echo, transport::App};",
        "fn f() { let _: crate::transport::App; }",
        "use super::super::transport::App;",
    ] {
        assert!(!violations(source, "domain").is_empty(), "{source}");
    }
    assert!(!violations("use crate::service::Thing;", "domain").is_empty());
    assert!(violations("use crate::{domain::Thing, service::Thing};", "service").is_empty());
    assert!(violations("use crate::domain::Thing;", "domain").is_empty());
}
