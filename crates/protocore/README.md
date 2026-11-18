# protocore (Rust crate)

The turn of the Protocore core, in Rust: the types and contracts, the ports a
host implements, and the `QueryEngine` that runs a turn over them on tokio. It
has no Python in it; the Python package `protocore` (the wheel `protocore-rust`)
is a binding over this crate (`crates/protocore-py`), and the OpenAI-compatible
provider is the sibling crate `protocore-openai`.

## A turn from Rust

A host gives the engine its ports (`protocore::ports::Ports`): the model
(`ports::llm::LlmProvider`), the tools (`ports::tools::ToolRegistry`, for which
`runtime::tool_registry::ToolRegistry` is the crate's own), the event stream,
the hook manager, the skill store and the blob store. It then admits a user
message (`QueryEngine::admit`), opens a drive (`ports::drive::NativeDrive::open`
gives the drive and the pull end of its events), and awaits
`QueryEngine::drive`; the turn's events (`runtime::events::envelope::TurnEvent`)
come out of the pull end as the turn makes them. A finished engine is written
out with `runtime::query_engine::snapshot::snapshot_with` and taken up by
another engine with `runtime::query_engine::resume::resume_from_snapshot`.
An engine whose run has ended is re-armed (`QueryEngine::rearm`) before it
admits the next one.

Two runnable examples show the whole of it:

```sh
cargo run -p protocore --example tool_turn        # the model calls a host tool, then answers
cargo run -p protocore --example snapshot_resume  # a run is written out, picked up and continued
```

Both use the in-memory adapters for the stores and a scripted model, so they
run offline. A real host puts `protocore_openai::OpenAiCompatProvider` (or its
own provider) where the scripted one is.

API documentation: `cargo doc --no-deps -p protocore -p protocore-openai --open`.

## Features

| feature | what it adds |
|---|---|
| `test-support` | `protocore::tests_support`: the in-memory adapters and test doubles (a scripted LLM provider, in-memory event stream, hook manager and blob store). For tests, the crate's examples and the Python binding, which ships them as `protocore.tests_support`. Off by default and hidden from the documentation. |

## Versioning and semver policy

The crate is versioned with the Python package it translates: `2.0.0-alpha.N`
is the translation of the upstream release `2.0.0aN` (`protocore::VERSION`
gives the upstream spelling, `protocore::UPSTREAM_COMMIT` the commit). Both
crates of the workspace, `protocore` and `protocore-openai`, carry the same
version and are released together. They are not published to crates.io
(`publish = false`): a Rust host depends on them by git revision or path and
pins that revision.

What the version promises:

- **Pre-release (`-alpha.N`, today): no compatibility promise.** Any alpha may
  change any public item. A host pins one revision and reads `CHANGELOG.md`
  before moving to the next one.
- **From the first release without a pre-release tag**, the usual Cargo semver
  rules apply to the public API: a breaking change bumps the major version, an
  addition the minor one, a fix the patch one.
- **The public API** is every item reachable from the crate root that is not
  `#[doc(hidden)]`. Not part of it: `tests_support` (feature `test-support`),
  hidden items, the text of error messages and log lines, and the exact
  sequence of events beyond what the upstream package documents.
- **Growth is not breakage.** Public enums and the public structs with public
  fields are `#[non_exhaustive]` wherever the workspace's own code does not
  build them field by field: a new variant or field is a minor change, so a
  host matches with a wildcard arm and builds such a struct through its
  constructor or `Default`. The types left exhaustive are the ones the binding
  or the tests build literally; adding a field to one of them is a breaking
  change and is announced as one.
- **Types of dependencies in signatures** (`serde_json::Value` and `Map`,
  `tokio`'s runtime, `futures` boxed futures) are part of the API:
  a breaking upgrade of one of them is a breaking change of this crate.
- **The minimum Rust version** (`rust-version` in `Cargo.toml`) may rise in a
  minor release; it never rises in a patch release.
- **Behaviour follows the upstream package.** A change that makes the turn do
  what the pinned upstream does is a fix, even where a host could observe it.
