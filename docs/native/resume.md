# Native port: area `resume`

Resume, background work, skills, live control.

Written by this area only (`export/owners.d/resume.toml`); the shared index is
[`docs/native.md`](../native.md).

## Current state

- Nothing of this area is translated yet: its modules are doc lines naming their source,
  and the facade binds stand-ins for its names.

## Files

Every file this area owns matches a pattern of `export/owners.d/resume.toml`, where the area
adds its new files.
Its gate fragments: `export/gate/subsets.d/resume.toml` (the upstream tests that answer
for it), `export/gate/native_exceptions.d/resume.toml`, `export/gate/log_messages.d/resume.toml`,
`export/gate/gate.d/resume.toml` (its checks) and `export/facade/native.d/resume.toml` (the
names the extension builds for its modules).
