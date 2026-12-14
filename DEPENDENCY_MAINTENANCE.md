# Dependency maintenance

This is the follow-up record for the unmaintained-package warnings from the
repository audit. These advisories report maintenance status; a new vulnerability
needs its own assessment even when it affects a package tracked here.

The [dependency security workflow](.github/workflows/security.yml) checks current
advisories on PRs, pushes, and every Monday. Review this record before releases
and when that workflow reports a change. Keep the warnings visible; this document
does not suppress advisories.

## Work and dependencies

The Jiff migration removes jd's direct and test uses of Chrono. Skim 5.9.0
removes the remaining `skim → chrono` and `skim → timer → chrono` paths, along
with the older `pin-utils` path. The minimum supported Rust version is now 1.91.

The upgrade branch includes PRs [#21](https://github.com/bgreenwell/jotdown-rs/pull/21),
[#22](https://github.com/bgreenwell/jotdown-rs/pull/22), and
[#23](https://github.com/bgreenwell/jotdown-rs/pull/23). Merge those PRs in that
order before the current Skim upgrade so their individual reviews remain clear.

| Advisory | Dependency path | Remaining action |
| --- | --- | --- |
| [pin-utils: RUSTSEC-2026-0441](https://rustsec.org/advisories/RUSTSEC-2026-0441) | Removed: `jd → skim 0.10.4 → nix 0.25.1 → pin-utils` | Keep absent during future upgrades. |
| [Chrono: RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543) | Removed: direct jd usage and the Skim/timer paths | Keep absent during future upgrades. |
| [bincode: RUSTSEC-2025-0141](https://rustsec.org/advisories/RUSTSEC-2025-0141) | `jd → syntect 5.3.0 → bincode 1.3.3` | Wait for an official syntect release with a maintained serialization backend. |
| [basic-toml: RUSTSEC-2026-0374](https://rustsec.org/advisories/RUSTSEC-2026-0374.html) | `jd → age 0.13 → i18n-embed tooling → i18n-config 0.4.8 → basic-toml 0.1.10` | Wait for an official localization-tooling release using maintained TOML parsing. |

## Skim verification

Skim is used as a library with its default features disabled. Verify Unicode
filtering, preview content, selected-ID output, arrow keys, cancellation, and
an empty notebook when upgrading it. Run terminal integration tests on Linux
and macOS, preserve the existing Windows behavior, and check Rust 1.91 explicitly.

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

Upstream's development branch has replaced bincode with `serde-wincode` (see
[the manifest](https://github.com/trishume/syntect/blob/master/Cargo.toml)).
Wait for an official release containing that change; do not pin an unreleased
revision or carry a local patch for this warning. Adopt the published migration
when available. A newly disclosed applicable
vulnerability or lack of a viable upstream path is a reason to reassess the
highlighting library. Validate Markdown rendering in a terminal, plain output
when piped, `NO_COLOR`, Unicode and multiline input, and the Nix build. Completion
requires bincode to disappear from the lockfile without losing those behaviors.

## Age localization tooling and basic-toml

Track [cargo-i18n](https://github.com/kellpossible/cargo-i18n), particularly
`i18n-config`, `i18n-embed`, and `i18n-embed-fl`, together with age releases. This
path parses localization configuration during compilation. It is separate from
the `toml` crate that parses jd's note frontmatter and configuration at runtime.

Upstream's development branch now uses maintained `toml` parsing (see
[the i18n-config manifest](https://github.com/kellpossible/cargo-i18n/blob/master/i18n-config/Cargo.toml)).
Wait for a compatible official release; do not pin an unreleased revision or
carry a local patch for this warning. Reassess if an applicable vulnerability
is disclosed or the tooling becomes incompatible with supported Rust.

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
cargo +1.91.0 check --locked --all-targets
```

`cargo tree -i` reports no matching package once a dependency is absent. Terminal
tests need a host that allows pseudo-terminals. Record the resolved versions,
remaining paths, and verification results in each migration PR, and update this
file when a tracked path is removed.
