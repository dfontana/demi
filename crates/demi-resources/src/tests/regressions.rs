use super::*;

fn catalog(root: &std::path::Path, kind: ResourceKind) -> ResourceCatalog {
    ResourceCatalog::load(
        vec![source(
            "fixture",
            kind,
            ResourceScope::Project,
            SourceTrust::Trusted,
            root,
        )],
        DiscoveryPolicy::default(),
    )
    .unwrap()
}

#[test]
fn review_r1_references_deny_shared_protected_names_but_allow_ordinary_files() {
    let root = tempfile::tempdir().unwrap();
    skill(root.path(), "demo", "demo", "Read references explicitly.");
    let protected = [
        ".env",
        "secrets.txt",
        "id_rsa",
        "private.key",
        "ID_ED25519",
        "Credentials.json",
        "refs/cert.pem",
        "refs/bundle.p12",
        "refs/bundle.pfx",
        "refs/cache.sqlite",
        "refs/state.db",
        "target/guide.md",
        "node_modules/guide.md",
        "dist/guide.md",
        "vendor/guide.md",
        ".hidden/guide.md",
        "refs/.env",
    ];
    for path in protected.into_iter().chain(["refs/guide.md", "guide.txt"]) {
        let path = root.path().join("demo").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "synthetic fixture content").unwrap();
    }
    let catalog = catalog(root.path(), ResourceKind::Skill);
    let selected = catalog.select_skill("demo").unwrap();
    for path in protected {
        assert!(
            matches!(
                selected.read_reference(path),
                Err(ResourceError::Unavailable)
            ),
            "protected reference accepted: {path}"
        );
    }
    for path in ["refs/guide.md", "guide.txt"] {
        let reference = selected.read_reference(path).unwrap();
        assert_eq!(reference.text(), "synthetic fixture content");
        assert!(reference.is_untrusted());
    }
}

#[test]
fn review_r1_discovery_filters_protected_skill_directories_and_prompt_paths() {
    let skills = tempfile::tempdir().unwrap();
    for (index, directory) in [".hidden", "secrets", "id_rsa", "private.key", "target"]
        .into_iter()
        .enumerate()
    {
        skill(
            skills.path(),
            directory,
            &format!("denied-{index}"),
            "not selected",
        );
    }
    skill(skills.path(), "ordinary", "ordinary", "allowed");
    let skill_catalog = catalog(skills.path(), ResourceKind::Skill);
    assert_eq!(skill_catalog.resources().len(), 1);
    assert!(skill_catalog.select_skill("ordinary").is_ok());

    let prompts = tempfile::tempdir().unwrap();
    for path in [".hidden.md", "credentials.md", "secrets.md", "ordinary.md"] {
        fs::write(
            prompts.path().join(path),
            "---\nname: ordinary\ndescription: harmless fixture\n---\nbody",
        )
        .unwrap();
    }
    let prompt_catalog = catalog(prompts.path(), ResourceKind::PromptTemplate);
    assert_eq!(prompt_catalog.resources().len(), 1);
    assert_eq!(
        prompt_catalog.resources()[0].provenance().relative_path(),
        "ordinary.md"
    );
    assert!(prompt_catalog.diagnostics().is_empty());
    assert!(prompt_catalog.select_prompt_template("ordinary").is_ok());
}

#[test]
fn review_r2_invalid_ignored_yaml_is_skipped_with_safe_diagnostics() {
    let root = tempfile::tempdir().unwrap();
    let deep = format!("extra: {}0{}\n", "[".repeat(3500), "]".repeat(3500));
    let aliases = alias_expansion();
    for (directory, extra) in [
        ("duplicate", "extra: SECRET-RAW-VALUE\nextra: second\n"),
        ("deep", deep.as_str()),
        ("aliases", aliases.as_str()),
    ] {
        let dir = root.path().join(directory);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {directory}\ndescription: malformed ignored field\n{extra}---\nbody"
            ),
        )
        .unwrap();
    }
    skill(root.path(), "healthy", "healthy", "valid body");
    let catalog = catalog(root.path(), ResourceKind::Skill);
    assert_eq!(catalog.resources().len(), 1);
    assert!(catalog.select_skill("healthy").is_ok());
    assert_eq!(catalog.diagnostics().len(), 3);
    for diagnostic in catalog.diagnostics() {
        assert_eq!(
            diagnostic.code,
            ResourceDiagnosticCode::MalformedFrontmatter
        );
        assert!(!format!("{diagnostic:?}").contains("SECRET-RAW-VALUE"));
        assert!(!diagnostic.message().contains("SECRET-RAW-VALUE"));
    }
}

fn alias_expansion() -> String {
    let mut yaml = "extra:\n  a: &a [0, 0, 0, 0, 0, 0, 0, 0]\n".to_owned();
    for (anchor, previous) in [('b', 'a'), ('c', 'b'), ('d', 'c')] {
        yaml.push_str(&format!(
            "  {anchor}: &{anchor} [{}]\n",
            vec![format!("*{previous}"); 8].join(", ")
        ));
    }
    yaml
}

#[test]
fn review_r3_template_body_limit_is_independent_of_short_or_long_header() {
    let root = tempfile::tempdir().unwrap();
    for (label, header_len) in [("short", 128), ("long", FRONTMATTER_LIMIT_BYTES)] {
        for (suffix, body_len) in [
            ("exact", MAX_PROMPT_TEMPLATE_BYTES),
            ("over", MAX_PROMPT_TEMPLATE_BYTES + 1),
        ] {
            let name = format!("{label}-{suffix}");
            let mut header = format!("---\nname: {name}\ndescription: template size fixture\n#");
            header.push_str(&"x".repeat(header_len - header.len() - 5));
            header.push_str("\n---\n");
            assert_eq!(header.len(), header_len);
            fs::write(
                root.path().join(format!("{name}.md")),
                header + &"a".repeat(body_len),
            )
            .unwrap();
        }
    }
    let catalog = catalog(root.path(), ResourceKind::PromptTemplate);
    assert_eq!(catalog.resources().len(), 4);
    for label in ["short", "long"] {
        assert_eq!(
            catalog
                .select_prompt_template(&format!("{label}-exact"))
                .unwrap()
                .template()
                .text()
                .len(),
            MAX_PROMPT_TEMPLATE_BYTES
        );
        assert!(
            matches!(
                catalog.select_prompt_template(&format!("{label}-over")),
                Err(ResourceError::ContentTooLarge)
            ),
            "over-limit {label} body accepted"
        );
    }
}

#[test]
fn review_r4_continued_boundary_fence_is_not_advertised() {
    let root = tempfile::tempdir().unwrap();
    let mut header = "---\nname: boundary\ndescription: boundary fixture\n#".to_owned();
    header.push_str(&"x".repeat(FRONTMATTER_LIMIT_BYTES - header.len() - 4));
    header.push_str("\n---");
    assert_eq!(header.len(), FRONTMATTER_LIMIT_BYTES);
    let dir = root.path().join("boundary");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("SKILL.md"), header + "NOT_A_CLOSING_FENCE\nbody").unwrap();
    let catalog = catalog(root.path(), ResourceKind::Skill);
    assert!(catalog.resources().is_empty());
    assert_eq!(catalog.diagnostics().len(), 1);
    assert_eq!(
        catalog.diagnostics()[0].code,
        ResourceDiagnosticCode::FrontmatterTooLarge
    );
}
