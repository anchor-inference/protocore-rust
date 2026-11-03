// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The templates compiled into the crate are the package's files, byte for
//! byte, and the registry names every one of them.

use std::collections::BTreeSet;
use std::path::PathBuf;

use protocore::prompts::{
    BUNDLED_INCLUDE_ALLOWLIST, BUNDLED_SOURCES, BUNDLED_TEMPLATES, OrderedMap, PromptTemplateError,
    Value, bundled_prompt_provider,
};

fn package_templates() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../python/protocore/prompts/templates")
}

#[test]
fn compiled_templates_are_the_package_files() {
    let dir = package_templates();
    let on_disk: BTreeSet<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let compiled: BTreeSet<String> = BUNDLED_SOURCES.iter().map(|(n, _)| n.to_string()).collect();
    assert_eq!(on_disk, compiled);
    for (name, source) in BUNDLED_SOURCES {
        let file = std::fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(&file, source, "{name}");
    }
}

#[test]
fn registry_and_allowlist_name_compiled_files() {
    let compiled: BTreeSet<&str> = BUNDLED_SOURCES.iter().map(|(n, _)| *n).collect();
    for (_, file) in BUNDLED_TEMPLATES {
        assert!(compiled.contains(file), "{file}");
    }
    for file in BUNDLED_INCLUDE_ALLOWLIST {
        assert!(compiled.contains(file), "{file}");
    }
    assert_eq!(BUNDLED_TEMPLATES.len(), 19);
}

#[test]
fn bundled_provider_renders_and_injects_the_date() {
    let provider = bundled_prompt_provider();
    assert!(std::ptr::eq(provider, bundled_prompt_provider()));
    let mut ctx = OrderedMap::new();
    for key in [
        "persona_md",
        "agent_descriptions",
        "environment_capabilities",
        "capabilities",
        "finalization_contract_block",
    ] {
        ctx.insert(key, Value::from(()));
    }
    let today = chrono::Local::now()
        .date_naive()
        .format("%Y-%m-%d")
        .to_string();
    let rendered = provider.render("leader_system", Some(ctx)).unwrap();
    assert!(rendered.starts_with("You are a Protocore agent.\nCurrent date: "));
    assert!(rendered.contains(&today));
    assert_eq!(
        provider.render("tool_result_interrupted", None).unwrap(),
        "Interrupted"
    );
    assert!(matches!(
        provider.render("leader_system", None),
        Err(PromptTemplateError::Render(m)) if m.contains("'agent_descriptions' is undefined")
    ));
}
