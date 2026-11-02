# Security

Report vulnerabilities the same way as the upstream core (`anchor-inference/protocore`): do not
open a public issue with an exploit. This repository is a translation of
that core; a bug in the native loop is as serious as the same bug in
Python.

The drop-in wheel runs host-supplied Python adapters inside the native
loop (PyO3, GIL, asyncio). Treat untrusted adapter code the same way
upstream already treats untrusted tools: it is the host’s job to
sandbox execution, not this crate’s.
