# Security

Report vulnerabilities the same way as `protocore-community`: do not
open a public issue with an exploit. This repository is a translation of
that core; a bug in the native loop is as serious as the same bug in
Python.

The drop-in wheel runs host-supplied Python adapters inside the native
loop (PyO3, GIL, asyncio). Treat untrusted adapter code the same way
community already treats untrusted tools: it is the host’s job to
sandbox execution, not this crate’s.
