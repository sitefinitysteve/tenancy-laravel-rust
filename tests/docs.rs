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

/// Where the README's links to the guide start. The parity guide links to the same pages from
/// the site's root.
const SITE: &str = "https://sitefinitysteve.github.io/tenancy-laravel-rust/guide/";

#[test]
fn the_readme_and_parity_guide_have_the_same_rows() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let guide =
        std::fs::read_to_string(root.join("docs/guide/feature-parity.md")).expect("the guide");
    let readme = std::fs::read_to_string(root.join("README.md")).expect("the README");

    let rows = |text: &str| -> Vec<String> {
        text.lines()
            .skip_while(|line| !line.starts_with("| Feature |"))
            .take_while(|line| !line.ends_with(" Coming from stancl/tenancy (PHP)"))
            .filter(|line| line.starts_with('|'))
            .map(|line| line.replace(&format!("]({SITE}"), "](/guide/"))
            .collect()
    };
    let guide = rows(&guide);
    let readme = rows(&readme);

    let mut features = 0;
    for row in &guide {
        let cells: Vec<_> = row.trim_matches('|').split('|').map(str::trim).collect();
        assert_eq!(
            cells.len(),
            4,
            "expected one feature and three Rust packages in {row}"
        );
        if matches!(cells[0], "Feature" | "---") {
            continue;
        }
        features += 1;
        for cell in &cells[1..] {
            let (status, note) = cell.split_once("<br>").unwrap_or((cell, ""));
            assert!(
                matches!(status, "✅" | "🟡" | "❌" | "➖"),
                "invalid status in {row}"
            );
            assert!(
                !note.contains("<br>"),
                "expected one note per package in {row}"
            );
        }
    }
    assert!(
        features >= 94,
        "only {features} features were found in the guide"
    );
    for (number, (expected, found)) in guide.iter().zip(&readme).enumerate() {
        assert_eq!(
            found,
            expected,
            "row {} of the README's table differs from the parity guide's",
            number + 1
        );
    }
    assert_eq!(
        readme.len(),
        guide.len(),
        "the README's table has {} rows and the parity guide's has {}",
        readme.len(),
        guide.len()
    );
}
