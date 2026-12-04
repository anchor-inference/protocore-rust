# shellcheck shell=bash disable=SC2034 # sourced; the scripts that source it read the values
# This Source Code Form is subject to the terms of the Mozilla Public
# License, v. 2.0. If a copy of the MPL was not distributed with this
# file, You can obtain one at https://mozilla.org/MPL/2.0/.
#
# Everything the CI runs that does not come from this repository or a lock
# file, pinned: container images by digest, downloaded tools by version and
# sha256. Sourced by scripts/gate_container.sh, gate_tools.sh,
# gate_manylinux.sh and gate_wheel_smoke.sh; one KEY=value per line, no
# expansion (export/scripts/check_workflow.py reads it as text too). A tool is
# fetched once, checked against its sha256 before every use, and refused when
# it does not match; the jobs print the digests and versions they ran with.
#
# To move a pin: pull the new image and take its digest
# (docker buildx imagetools inspect <image>:<tag>), or the new release's
# .sha256 file, and change the line; the CI reports both in its log.

# buildpack-deps:bookworm (Debian 12: gcc, git and python3 3.11 in /usr/bin): the container of the jobs that run
# the gate, the matrix, the debug wheels, the stack-depth test and the aarch64 smoke.
GATE_IMAGE_GATE=buildpack-deps@sha256:f53cd4c58cdb96a467b98696cd510a949ef4ccd7d23e07b75107de754773007a
# quay.io/pypa/manylinux_2_28_x86_64 (AlmaLinux 8, glibc 2.28, CPython 3.9-3.15 in /opt/python):
# the x86_64 build and the sdist, the manifest, the x86_64 smoke.
GATE_IMAGE_X86_64=quay.io/pypa/manylinux_2_28_x86_64@sha256:15b2f7023f20045b764d4d2afbcfae92a198ef6fb8706c6fa3f7c9adc08d0c5f
# quay.io/pypa/manylinux_2_28_aarch64: only its root filesystem, for the aarch64 smoke under QEMU user mode.
GATE_IMAGE_AARCH64=quay.io/pypa/manylinux_2_28_aarch64@sha256:42248b7127c8a2fefd5d9ccb7ee80e70b7708c889208e86c78514f04d1279e69
# ghcr.io/rust-cross/manylinux_2_28-cross:aarch64 (the image maturin-action uses): the aarch64 cross build.
GATE_IMAGE_AARCH64_CROSS=ghcr.io/rust-cross/manylinux_2_28-cross@sha256:ca53fa07ecf1c3e6408c51fbca64c036d9d29af832d3f8bb954910e89097f275

# uv: export/gate/reference_env.toml's `uv` (check_workflow.py holds them equal).
GATE_UV_VERSION=0.13.9
GATE_UV_SHA256_X86_64=a7fbaff2b9a271d85c1bdb540941090fd1ce011797b4abeb48e4dcd39c2471d5
# The same uv for the wheels of the hosted Windows and macOS runners (scripts/gate_platform.sh): the
# uv-<target> archives of the release, by the .sha256 files published beside them.
GATE_UV_SHA256_WIN_AMD64=edd61f7f5728a56cc62455386661860bdfc7bab65872f39b0c25bdcc1d8e1beb
GATE_UV_SHA256_MACOS_ARM64=5aeca67f2283f75235de40d0bd9c0a5bbc5fce23b6d48b3bf9fa1b2db08382ca
GATE_UV_SHA256_MACOS_X86_64=617a3211261b0fc739562f0071aa34e9739797c510208ede8e2977c30903d041
# The IANA database for zoneinfo, which Windows does not have and the binding tests' probes read zones from:
# installed beside export/gate/requirements.lock in the Windows binding run alone, by the hash of its wheel on PyPI.
GATE_TZDATA_WINDOWS="tzdata==2026.6 --hash=sha256:0a10eec6e13ef16b627fabed9a5f2ba61a62b1c67f327305f4e7e412a70b4aec"
# rustup-init; the toolchain itself is rust-toolchain.toml's, checked by rustup against the channel's manifest.
GATE_RUSTUP_VERSION=1.29.3
GATE_RUSTUP_SHA256_X86_64=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55
# The nightly Miri and cargo-fuzz run on (hosted jobs).
GATE_NIGHTLY=nightly-2026-11-12
# PyYAML for check_workflow.py (gate_tools.sh `python`, on reference_env.toml's `python`): the manylinux x86_64
# wheels for CPython 3.11, 3.12 and 3.14.
GATE_PYYAML_VERSION=6.0.3
GATE_PYYAML_SHA256=b8bb0864c5a28024fac8a632c443c87c5aa6f215c0b126c449ae1a150412f31d
GATE_PYYAML_SHA256_CP312=ba1cc08a7ccde2d2ec775841541641e4548226580ab850948cbfda66a1befcdc
GATE_PYYAML_SHA256_CP314=c458b6d084f9b935061bc36216e8a69a7e293a2f1e68bf956dcd9e6cbcd143f5
# qemu-aarch64-static (multiarch/qemu-user-static v7.2.0-1) for the aarch64 smoke.
GATE_QEMU_URL=https://github.com/multiarch/qemu-user-static/releases/download/v7.2.0-1/qemu-aarch64-static
GATE_QEMU_SHA256=dce64b2dc6b005485c7aa735a7ea39cb0006bf7e5badc28b324b2cd0c73d883f
# Python tools of the build, by version; the sha256 of every file of them and of their dependencies is in
# export/gate/build_tools.lock (scripts/gate_tools.sh installs exactly that, with uv, into the job's own HOME).
GATE_MATURIN_VERSION=1.15.0
GATE_AUDITWHEEL_VERSION=6.8.2
