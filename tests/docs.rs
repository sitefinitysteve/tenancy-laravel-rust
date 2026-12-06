//! The docs that point at the tests, checked against the tests.

use std::path::Path;

const REPOSITORY: &str = "https://github.com/sitefinitysteve/tenancy-laravel-rust/blob/main/";

#[test]
fn every_test_the_docs_point_at_exists() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let page = std::fs::read_to_string(root.join("docs/guide/proof.md")).expect("the page");

    let mut checked = 0;
    // Each test is linked as [`name`](REPOSITORY + tests/file.rs).
    for link in page.split("[`").skip(1) {
        let Some((name, rest)) = link.split_once("`](") else {
            continue;
        };
        let Some(path) = rest
            .split_once(')')
            .and_then(|(url, _)| url.strip_prefix(REPOSITORY))
        else {
            continue;
        };
        if !path.starts_with("tests/") {
            continue;
        }
        let source = std::fs::read_to_string(root.join(path))
            .unwrap_or_else(|_| panic!("the page links to `{path}`, which doesn't exist"));
        // `tests/load.rs` itself is linked by its name, as a file.
        if name == path {
            continue;
        }
        assert!(
            source.contains(&format!("fn {name}(")),
            "the page names `{name}` in `{path}`, which has no such test"
        );
        checked += 1;
    }

    assert!(checked > 50, "only {checked} tests were found on the page");
}
