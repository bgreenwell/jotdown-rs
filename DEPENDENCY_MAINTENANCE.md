# Dependency maintenance

This is the follow-up record for the unmaintained-package warnings from the
repository audit. These advisories report maintenance status; a new vulnerability
needs its own assessment even when it affects a package tracked here.

The [dependency security workflow](.github/workflows/security.yml) checks current
advisories on PRs, pushes, and every Monday. Review this record before releases
and when that workflow reports a change. Keep the warnings visible; this document
does not suppress advisories.

## Work and dependencies

The date/time branch includes the verified skim update and resolves their shared
lockfile changes. Merge the PRs in this order; PR #22 then shows only its additional
date/time changes. Check the combined dependency tree after merging:

1. [Skim cleanup, PR #21](https://github.com/bgreenwell/jotdown-rs/pull/21): upgrade
   0.10.4 to 0.20.5, removing the old `nix`/`pin-utils` path while keeping Rust 1.88.
2. [Date/time migration, PR #22](https://github.com/bgreenwell/jotdown-rs/pull/22):
   replace jd's direct and test uses of Chrono with Jiff. Chrono remains under
   `skim` and `timer` on non-Windows builds.
3. Track the upstream paths below. `syntect 5.3.0` and `i18n-config 0.4.8` were the
   latest published versions inspected for this review; neither removes its
   corresponding unmaintained dependency.

| Advisory | Dependency path | Remaining action |
| --- | --- | --- |
| [pin-utils: RUSTSEC-2026-0441](https://rustsec.org/advisories/RUSTSEC-2026-0441) | Original: `jd → skim 0.10.4 → nix 0.25.1 → pin-utils` | Removed by PR #21; verify it stays absent after combining changes. |
| [Chrono: RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543) | After PR #22: `jd → skim → chrono`, and `skim → timer → chrono` | Resolve the compiler-minimum decision described below. |
| [bincode: RUSTSEC-2025-0141](https://rustsec.org/advisories/RUSTSEC-2025-0141) | `jd → syntect 5.3.0 → bincode 1.3.3` | Adopt a published syntect release with a maintained serialization backend. |
| [basic-toml: RUSTSEC-2026-0374](https://rustsec.org/advisories/RUSTSEC-2026-0374.html) | `jd → age 0.13 → i18n-embed tooling → i18n-config 0.4.8 → basic-toml 0.1.10` | Adopt a published localization-tooling release using maintained TOML parsing. |

## Skim and the remaining Chrono path

Skim 0.20.5 is the upgrade validated on Rust 1.88. The inspected 1.0.1, 1.11.2,
and 3.4.0 sources call character-boundary APIs unavailable on Rust 1.88, despite
not declaring a minimum compiler version. Skim 5.9.0 explicitly requires 1.91.
The 3.4.0 trial also failed against its resolved frizbee 0.8.3 dependency.

Revisit when the project accepts Rust 1.91 or a suitable upstream backport is
published. Prefer the current maintained skim once the compiler policy allows
it. Do not substitute an unverified intermediate version simply because it lacks
`rust-version` metadata.

Completion requires no Chrono or timer dependency in the resolved tree. Verify
Unicode filtering, preview content, selected-ID output, arrow keys, cancellation,
and an empty notebook. Run terminal integration tests on Linux and macOS, and
preserve the existing Windows behavior. Update the Cargo minimum, README, and
MSRV CI job together if the minimum changes.

## Syntect and bincode

Track [syntect's replacement discussion](https://github.com/trishume/syntect/issues/606)
and its published releases. jd loads syntect's bundled syntax and theme data;
it does not accept user-supplied binary syntax dumps. Notes themselves are parsed
as text, with TOML frontmatter and JSON/ZIP import/export. Bincode is not the
journal's storage format.

The enabled `parsing`, `default-syntaxes`, and `default-themes` features require
syntect's dump support and thus bincode. Removing that feature without changing
the implementation would break highlighting. Replacing bincode directly in
jd's manifest would not migrate syntect's code or serialized data.

Adopt a published upstream migration when available. A newly disclosed applicable
vulnerability or lack of a viable upstream path is a reason to reassess the
highlighting library. Validate Markdown rendering in a terminal, plain output
when piped, `NO_COLOR`, Unicode and multiline input, and the Nix build. Completion
requires bincode to disappear from the lockfile without losing those behaviors.

## Age localization tooling and basic-toml

Track [cargo-i18n](https://github.com/kellpossible/cargo-i18n), particularly
`i18n-config`, `i18n-embed`, and `i18n-embed-fl`, together with age releases. This
path parses localization configuration during compilation. It is separate from
the `toml` crate that parses jd's note frontmatter and configuration at runtime.

Prefer an upstream migration to maintained TOML parsing and a compatible released
dependency update. Do not maintain a local fork of the encryption dependency just
to silence this warning. Reassess if an applicable vulnerability is disclosed,
the tooling becomes incompatible with supported Rust, or an upstream replacement
becomes available.

Verify a clean build, existing encrypted-note fixtures, encryption/decryption,
editor round trips, and imports into encrypted journals. Completion requires the
`basic-toml` dependency to disappear while existing keys and notes stay readable.

## Verification commands

Run these on the branch or merged revision being evaluated:

```sh
cargo tree --locked --target all -i chrono
cargo tree --locked --target all -i pin-utils
cargo tree --locked --target all -i bincode
cargo tree --locked --target all -i basic-toml
cargo audit --file Cargo.lock
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo +1.88.0 check --locked --all-targets
```

`cargo tree -i` reports no matching package once a dependency is absent. Terminal
tests need a host that allows pseudo-terminals. Record the resolved versions,
remaining paths, and verification results in each migration PR, and update this
file when a tracked path is removed.
