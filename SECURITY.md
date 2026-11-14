# Security

## Supported versions

The project is pre-release. Only the latest version (`2.0.0a26`) receives
security fixes; there are no maintained back-branches.

## Reporting a vulnerability

Do not open a public issue with an exploit. Report privately, to the maintainer of the
repository that publishes this package. A flaw in behaviour shared with the
upstream core (`anchor-inference/protocore`) may also be reported there, through its
[private vulnerability reporting](https://github.com/anchor-inference/protocore/security/advisories/new).

Include the affected version, how the engine was wired (which adapters, which
`RuntimeConstants` were off the defaults), a reproduction, and what an attacker gets.
A reproduction and a description of what looked wrong are enough.

## Scope

This package is a translation of the upstream core: a bug in the native loop is as
serious as the same bug in Python. In addition, because it is a native extension
loaded into the host's interpreter, these are in scope and handled as security
issues:

- a crash, abort or memory-safety fault of the extension (`protocore._rs`) that input
  from outside the host can cause: a model's streamed output, a tool result, a
  prompt template, a snapshot given to `resume`, a server's HTTP response;
- unbounded memory or CPU use caused by such input;
- the native OpenAI-compatible provider sending a credential where the endpoint spec
  did not say to (an `api_key` is kept out of `Debug` output), or accepting a
  certificate it should refuse.

Out of scope: what a model says or what a tool does. As upstream, it is the host's job
to sandbox tools; the engine does not.

## Trust boundary

The drop-in wheel calls host-supplied Python objects (tools, hooks, stores, policies,
providers, callbacks) on the event loop's thread, in the task that consumes the turn.
Treat untrusted adapter code the way upstream treats untrusted tools: the host
sandboxes execution, not this package.

Environment variables (`PROTOCORE_TOKIO_WORKERS`, `PROTOCORE_RT_SPIN_US`,
`PROTOCORE_RT_INLINE_MAX_HISTORY`, and the proxy and certificate variables the native
provider reads) are trusted configuration of the process, as `HTTP_PROXY` is for
`httpx`.

## Disclosure

We coordinate disclosure with you and credit you in the release notes unless you would
rather we did not.
