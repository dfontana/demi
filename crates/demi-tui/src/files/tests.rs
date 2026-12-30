use std::cell::Cell;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use super::*;

fn token(text: &str) -> Option<AtToken> {
    at_token(text, text.chars().count())
}

#[test]
fn at_token_uses_character_offsets_and_whitespace_boundaries() {
    assert_eq!(token("@").unwrap().query, "");
    assert_eq!(token("see @src/ma").unwrap().query, "src/ma");
    assert_eq!(token("see\n@x").unwrap().start, 4);
    assert_eq!(token("mail a@b"), None);
    assert_eq!(token("@done "), None);
    assert_eq!(token("@\"closed\""), None);
    assert_eq!(token("@\"closed\" @next").unwrap().query, "next");
    let t = at_token("@src/main.rs tail", 4).unwrap();
    assert_eq!((t.start, t.end, t.query.as_str()), (0, 12, "src"));
    assert_eq!(leading_at_token(" @x", 3), None);
}

#[test]
fn quoted_reference_with_embedded_at_replaces_its_full_token() {
    let before = "é @\"my @notes";
    let text = format!("{before}/old draft.md\" and continue");
    let cursor = before.chars().count();
    let t = at_token(&text, cursor).unwrap();
    assert_eq!(t.start, 2);
    assert_eq!(t.query, "my @notes");
    assert_eq!(t.end, "é @\"my @notes/old draft.md\"".chars().count());
    let t = leading_at_token("@\"my @notes/\"", 1).unwrap();
    assert_eq!((t.start, t.end, t.query.as_str()), (0, 13, ""));
    let text = "Read @\"unclosed path and surrounding prose";
    let cursor = "Read @\"unclosed path".len();
    let t = at_token(text, cursor).unwrap();
    assert_eq!(t.query, "unclosed path");
    assert_eq!(
        t.end, cursor,
        "do not replace unrelated text without a closing quote"
    );
}

#[test]
fn insertion_preserves_explicit_quotes_and_distinguishes_browsing() {
    let folder = Entry {
        path: "../répo/".into(),
    };
    assert_eq!(insertion(&folder, true, true), ("@\"../répo/\"".into(), 10));
    assert_eq!(
        insertion(&folder, false, true),
        ("@\"../répo/\" ".into(), 12)
    );
    let folder = Entry {
        path: "my dir/".into(),
    };
    assert_eq!(insertion(&folder, true, false), ("@\"my dir/\"".into(), 9));
    let file = Entry {
        path: "~/my file.md".into(),
    };
    assert_eq!(
        insertion(&file, true, false),
        ("@\"~/my file.md\" ".into(), 16)
    );
}

fn spec(cwd: &Path, query: &str) -> SearchSpec {
    SearchSpec {
        query: query.into(),
        cwd: cwd.into(),
        home: None,
        anchor: Anchor::Relative,
        directories_only: false,
    }
}

fn paths(page: &Page) -> Vec<&str> {
    page.rows.iter().map(|row| row.path.as_str()).collect()
}

fn write(root: &Path, path: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, "").unwrap();
}

#[test]
fn all_prefix_spellings_search_recursively_but_keep_their_insertion_anchor() {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("home");
    let repo = home.join("code/repo");
    write(&repo, "src/parser/file.py");
    let absolute = format!("{}/", repo.display());
    let mut cache = SearchCache::default();
    for prefix in ["", "./", "../repo/", "~/code/repo/", &absolute] {
        let mut q = spec(&repo, &format!("{prefix}file.py"));
        q.home = Some(home.clone());
        let page = cache.search(&q, || false).unwrap();
        assert_eq!(paths(&page), [format!("{prefix}src/parser/file.py")]);
        assert!(!page.has_self);
    }
    let mut q = spec(&repo, "file.py");
    q.home = Some(home.clone());
    q.anchor = Anchor::Launch;
    assert_eq!(
        paths(&cache.search(&q, || false).unwrap()),
        ["~/code/repo/src/parser/file.py"]
    );
    q.home = Some(fixture.path().join("elsewhere"));
    assert_eq!(
        paths(&cache.search(&q, || false).unwrap()),
        [format!("{absolute}src/parser/file.py")]
    );
    q.home = Some(home);
    q.anchor = Anchor::Absolute;
    q.query = "~/code/repo/file.py".into();
    assert_eq!(
        paths(&cache.search(&q, || false).unwrap()),
        [format!("{absolute}src/parser/file.py")]
    );
}

#[test]
fn exact_path_then_exact_basename_precede_fuzzy_ties() {
    let f = tempfile::tempdir().unwrap();
    for path in [
        "file.py",
        "src/parser/file.py",
        "z/file.py",
        "a/file.py",
        "filer.py",
    ] {
        write(f.path(), path);
    }
    let mut cache = SearchCache::default();
    let page = cache.search(&spec(f.path(), "file.py"), || false).unwrap();
    assert_eq!(
        paths(&page),
        [
            "file.py",
            "a/file.py",
            "z/file.py",
            "src/parser/file.py",
            "filer.py"
        ]
    );
}

#[test]
fn unresolved_directory_matches_the_whole_tail_and_requires_explicit_choice() {
    let f = tempfile::tempdir().unwrap();
    for path in [
        "code/repo/src/parser/file.py",
        "code/repo-old/file.py",
        "code/src/file.py",
    ] {
        write(f.path(), path);
    }
    let mut cache = SearchCache::default();
    let page = cache
        .search(&spec(f.path(), "code/rp/file.py"), || false)
        .unwrap();
    assert!(page.needs_choice);
    assert!(!page.has_self);
    assert_eq!(paths(&page).len(), 2);
    assert!(paths(&page).contains(&"code/repo/src/parser/file.py"));
    assert!(paths(&page).contains(&"code/repo-old/file.py"));
    assert!(
        cache
            .search(&spec(f.path(), "code/missing/../file.py"), || false)
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        cache
            .search(&spec(f.path(), "code/src/file.py/child"), || false)
            .is_err()
    );
}

#[test]
fn empty_tails_offer_self_then_shallow_lexical_children_and_can_filter_files() {
    let f = tempfile::tempdir().unwrap();
    for path in [
        "repo/docs/sub/manual.md",
        "repo/.gitignore",
        "repo/src/lib.rs",
    ] {
        write(f.path(), path);
    }
    fs::create_dir(f.path().join("empty")).unwrap();
    let mut cache = SearchCache::default();
    let page = cache.search(&spec(f.path(), ""), || false).unwrap();
    assert!(!page.has_self);
    assert!(page.needs_choice);
    assert_eq!(&paths(&page)[..2], ["empty/", "repo/"]);
    let mut q = spec(f.path(), "repo/");
    let page = cache.search(&q, || false).unwrap();
    assert!(page.has_self);
    assert_eq!(
        &paths(&page)[..4],
        ["repo/", "repo/.gitignore", "repo/docs/", "repo/src/"]
    );
    q.directories_only = true;
    let page = cache.search(&q, || false).unwrap();
    assert!(page.rows.iter().all(Entry::is_dir));
    assert_eq!(
        paths(&page),
        ["repo/", "repo/docs/", "repo/src/", "repo/docs/sub/"]
    );
    q.query = "empty/".into();
    let page = cache.search(&q, || false).unwrap();
    assert!(page.has_self);
    assert_eq!(paths(&page), ["empty/"]);
}

#[test]
fn bare_discovery_disambiguates_literal_home_like_names() {
    let f = tempfile::tempdir().unwrap();
    write(f.path(), "~/note");
    write(f.path(), "~draft");
    let mut cache = SearchCache::default();
    let page = cache.search(&spec(f.path(), ""), || false).unwrap();
    assert_eq!(paths(&page), ["./~/", "./~draft", "./~/note"]);
    let page = cache.search(&spec(f.path(), "./~draft"), || false).unwrap();
    assert_eq!(paths(&page), ["./~draft"]);
    let page = cache.search(&spec(f.path(), "./~/"), || false).unwrap();
    assert!(page.has_self);
    assert_eq!(paths(&page), ["./~/", "./~/note"]);
}

#[test]
fn home_and_parent_aliases_offer_self_and_a_shallow_page() {
    let f = tempfile::tempdir().unwrap();
    let home = f.path().join("house");
    write(&home, "code/repo/src/file.py");
    symlink(&home, f.path().join("linked")).unwrap();
    let cwd = home.join("code");
    let mut q = spec(&cwd, "");
    q.home = Some(home.clone());
    let mut cache = SearchCache::default();
    for (typed, inserted) in [
        ("~", "~/"),
        ("..", "../"),
        ("../../linked/", "../../linked/"),
    ] {
        q.query = typed.into();
        let page = cache.search(&q, || false).unwrap();
        assert!(page.has_self && page.limited);
        assert_eq!(
            paths(&page),
            [inserted.to_string(), format!("{inserted}code/")]
        );
    }
    q.query = "../..//".into();
    let page = cache.search(&q, || false).unwrap();
    assert!(page.has_self && page.limited);
    assert_eq!(paths(&page), ["../..//", "../..//house/", "../..//linked/"]);
    q.query = "~//code".into();
    assert!(cache.search(&q, || false).unwrap().rows.is_empty());
    q.query = "~somebody/code".into();
    assert!(cache.search(&q, || false).unwrap().rows.is_empty());
    assert!(cache.search(&spec(&cwd, "~/"), || false).is_err());
}

#[test]
fn ignores_prune_discovery_but_exact_literals_are_available() {
    let f = tempfile::tempdir().unwrap();
    for path in [
        "src/public.rs",
        "target/deep/hidden.rs",
        ".jj/secret",
        ".git/secret",
        "bad\nname",
        "bad\"name",
    ] {
        write(f.path(), path);
    }
    fs::write(f.path().join(".gitignore"), "/target/\n").unwrap();
    symlink(f.path().join("src"), f.path().join("alias")).unwrap();
    symlink(f.path().join(".jj"), f.path().join("vcs-alias")).unwrap();
    symlink(f.path(), f.path().join("src/up")).unwrap();
    symlink(f.path().join("missing"), f.path().join("broken")).unwrap();
    let mut cache = SearchCache::default();
    let page = cache.search(&spec(f.path(), ""), || false).unwrap();
    assert_eq!(
        paths(&page),
        [".gitignore", "alias/", "src/", "src/public.rs", "src/up/"]
    );
    let page = cache
        .search(&spec(f.path(), "target/deep/"), || false)
        .unwrap();
    assert_eq!(paths(&page), ["target/deep/"]);
    let page = cache
        .search(&spec(f.path(), "target/deep/hidden.rs"), || false)
        .unwrap();
    assert_eq!(paths(&page), ["target/deep/hidden.rs"]);
    let page = cache
        .search(&spec(f.path(), "alias/public.rs"), || false)
        .unwrap();
    assert_eq!(paths(&page), ["alias/public.rs"]);
    assert!(cache.search(&spec(f.path(), "broken/x"), || false).is_err());
    assert!(
        cache
            .search(&spec(f.path(), "vcs-alias/x"), || false)
            .is_err()
    );
    assert!(
        cache
            .search(&spec(f.path(), ".jj/secret"), || false)
            .unwrap()
            .rows
            .is_empty()
    );
}

#[test]
fn alias_discovery_honors_spelled_ignores_without_reusing_the_targets_listing() {
    let f = tempfile::tempdir().unwrap();
    let repo = f.path();
    write(repo, "real/nested/secret");
    write(repo, "real/visible");
    fs::write(repo.join(".gitignore"), "/alias\n/filtered/nested/\n").unwrap();
    symlink("real", repo.join("alias")).unwrap();
    symlink("real", repo.join("filtered")).unwrap();
    let mut cache = SearchCache::default();
    let real = cache.search(&spec(repo, "real/"), || false).unwrap();
    assert!(paths(&real).contains(&"real/nested/secret"));
    for (query, expected) in [
        ("alias/", &["alias/"][..]),
        ("alias/nested/", &["alias/nested/"]),
        ("alias/nested/sec", &[]),
        ("alias/nested/secret", &["alias/nested/secret"]),
        ("filtered/", &["filtered/", "filtered/visible"]),
    ] {
        let page = cache.search(&spec(repo, query), || false).unwrap();
        assert_eq!(paths(&page), expected, "{query}");
    }
    assert_eq!(cache.search(&spec(repo, "real/"), || false).unwrap(), real);
}

#[test]
fn cap_counts_ignored_entries_and_still_allows_exact_literals() {
    let f = tempfile::tempdir().unwrap();
    for path in ["a", "b", "c", "d"] {
        write(f.path(), path);
    }
    fs::write(f.path().join(".ignore"), "*\n").unwrap();
    let mut cache = SearchCache::default();
    let p = cache
        .search_with_limit(&spec(f.path(), ""), &|| false, 2)
        .unwrap();
    assert!(p.limited && p.rows.is_empty());
    let p = cache
        .search_with_limit(&spec(f.path(), "d"), &|| false, 2)
        .unwrap();
    assert!(p.limited);
    assert_eq!(paths(&p), ["d"]);
}

#[test]
fn stable_page_is_capped_including_self_and_reuses_its_scan() {
    let f = tempfile::tempdir().unwrap();
    for n in 0..105 {
        write(f.path(), &format!("f{n:03}"));
    }
    let mut cache = SearchCache::default();
    let page = cache.search(&spec(f.path(), "./"), || false).unwrap();
    assert_eq!(page.rows.len(), 100);
    assert_eq!(page.rows.first().unwrap().path, "./");
    assert_eq!(page.rows.last().unwrap().path, "./f098");
    assert!(page.limited);
    write(f.path(), "f0-new");
    assert_eq!(cache.search(&spec(f.path(), "./"), || false).unwrap(), page);
    let page = cache.search(&spec(f.path(), "./f0-new"), || false).unwrap();
    assert_eq!(
        page.rows.first().unwrap().path,
        "./f0-new",
        "fresh exact probe even with a cached scan"
    );
}

#[test]
fn cancelled_work_does_not_cache_a_partial_listing_and_huge_queries_fail_early() {
    let f = tempfile::tempdir().unwrap();
    for n in 0..65 {
        write(f.path(), &format!("{n:02}/file"));
    }
    let calls = Cell::new(0);
    let mut cache = SearchCache::default();
    let q = spec(f.path(), "file");
    assert!(
        cache
            .search(&q, || {
                calls.set(calls.get() + 1);
                calls.get() > 20
            })
            .is_err()
    );
    let page = cache.search(&q, || false).unwrap();
    assert_eq!(page.rows.len(), 65);
    assert!(
        cache
            .search(&spec(f.path(), &"a/".repeat(5000)), || false)
            .is_err()
    );
    assert!(
        cache
            .search(&spec(&f.path().join("missing"), ""), || false)
            .is_err()
    );
}
