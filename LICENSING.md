# Licensing

All source code in this repository is licensed under [Apache-2.0](LICENSE).

Some binaries built from it link [Turnkey QuorumOS](https://github.com/tkhq/qos)
(the `qos_*` crates), which is licensed AGPL-3.0-only. Those binaries are
therefore covered by AGPL-3.0 as a whole when built. This page says which parts
those are, and what that means for you.

This is our reading of the licenses, not legal advice. If your use depends on
it, ask your own counsel.

## What you can use freely

| Crates | Built artifact | License of what you ship |
|---|---|---|
| `generated`, `visualsign`, `visualsign-*` (every chain decoder) | Library | Apache-2.0 |
| `parser_cli`, `parser_cli_core` | CLI | Apache-2.0 |
| Other internal crates and tools not listed below | | Apache-2.0 |

Nothing these crates depend on, directly or transitively, uses a copyleft
license. That includes dev-dependencies, and CI enforces it (see
[How it's enforced](#how-its-enforced)). You can embed the libraries in a
closed-source wallet, backend or service without any obligation beyond
Apache-2.0's (keep the license and notices).

## What links QuorumOS (AGPL-3.0)

| Crate | What it is | Why it links QuorumOS |
|---|---|---|
| `parser_app` | The enclave pivot that parses and signs | QuorumOS is its enclave runtime (`qos_core`) |
| `parser_http_server` | HTTP pivot that runs in the enclave | Enclave runtime and Nitro attestation (`qos_nsm`) |
| `tvc-attestation` | In-enclave attestation for a pivot | QuorumOS manifest and Nitro attestation |
| `parser_grpc_server` | gRPC server around `parser_app` | Runs `parser_app`'s QuorumOS services |
| `parser_gateway` | Host-side gateway that checks enclave signatures | `qos_p256` keys, `qos_crypto`, and `host_primitives` |
| `host_primitives` | Host-side helpers and Turnkey wire types | `qos_core` socket client |
| `integration`, `library_integration_test` (`src/examples`) | Tests | Start the binaries above |
| `tools/tvc-deploy` | Deploy helper | `qos_p256` to mint operator keys |

The source of these crates is still Apache-2.0. A binary or container image
built from them includes QuorumOS, so whoever distributes that build, or runs a
modified version of it as a network service, has to meet AGPL-3.0's terms for
the build as a whole. In particular:

- **Running it unmodified.** The source of a deployed enclave is already
  public, and an attestation pins the exact build. Pointing users to the tag
  the build came from, plus the build files (Containerfiles, `Cargo.lock`, the
  pinned QuorumOS revision), is how we offer the corresponding source.
- **Running a modified version as a service.** AGPL-3.0 section 13 requires
  offering your modified source to the users who interact with it over the
  network. Putting `parser_gateway` or another proxy in front of the enclave
  doesn't change that.
- **Licensing alternative.** If AGPL-3.0's terms don't fit how you use
  QuorumOS, that's a question for Turnkey, which holds the copyright to it.

None of this applies to the libraries in the first table, even when they run
inside the enclave: the obligation attaches to the combined binary, not to the
libraries' own license.

## Rules for contributors

- New crates declare `license.workspace = true` (Apache-2.0).
- A crate only joins the QuorumOS tier if it has to link QuorumOS. Library
  and client code must not.
- Call QuorumOS through its crates; never copy QuorumOS source into this
  repository. Copied code would carry QuorumOS's AGPL-3.0 into our own files.
- Don't add a GPL, LGPL or AGPL license to the allowlist to get a dependency
  in. Pick a permissively licensed alternative, or raise it in the PR.

## How it's enforced

`make -C src licenses` runs [cargo-deny](https://github.com/EmbarkStudios/cargo-deny)
in CI, in two passes:

1. Every crate outside the QuorumOS tier (`QUORUMOS_TIER` in `src/Makefile`) is
   checked against `src/deny.toml`, an allowlist of permissive licenses with no
   exceptions. Any copyleft crate in their dependency graph fails the build.
2. All crates, plus `tools/tvc-deploy`, are checked against `src/deny.toml`
   plus `src/deny-quorumos.toml`. That file allows AGPL-3.0 only for the listed
   QuorumOS crates at their pinned versions, so a new copyleft dependency, or a
   QuorumOS upgrade, needs a reviewed change.

## Reducing the AGPL footprint

Upstream relicensed `qos_hex` to Apache-2.0; the rest of QuorumOS is still
AGPL-3.0. Two host-side crates could leave the QuorumOS tier:

- `tools/tvc-deploy` uses QuorumOS only to mint P-256 operator keys.
- `parser_gateway` uses it for P-256 keys and SHA-256, and through
  `host_primitives`, whose Turnkey wire types sit next to a `qos_core` socket
  client. It needs those types split out as well.

Both need a byte-compatibility check against QuorumOS's key encoding before
switching. The enclave binaries link QuorumOS as their runtime and stay in the
tier.
