# Releasing

Checklist for cutting a release of the zeughaus workspace. Every crate of the
workspace is versioned together from `[workspace.package]` and published in
one go.

`main` carries the next version with a `-dev` suffix (`0.1.0-dev`); a release
replaces it with the release number (`0.1.0-alpha.1`, `0.1.0`, ...) and a new
`-dev` cycle begins afterwards. The `-dev` version is never published. Under
semver's pre-release ordering `0.1.0-alpha.N < 0.1.0-beta.N < 0.1.0-dev <
0.1.0-rc.N < 0.1.0`, so the next alpha after a `-dev` cycle sorts below it;
that is harmless because nothing resolves against `-dev` but the workspace
itself.

## 1. Pick the version

Pre-1.0 under Cargo's rules: a public-API break is a minor bump
(`0.1.x` -> `0.2.0`), anything else a patch bump. Before `0.1.0` the releases
are pre-releases: `0.1.0-alpha.N`, then `0.1.0-beta.N`, `0.1.0-rc.N`.

## 2. Bump the version

The root `Cargo.toml` holds it in `[workspace.package] version` and in the
`version` of every in-tree entry of `[workspace.dependencies]`
(`zeughaus-*`, `iced_tabs`): crates.io strips the `path` of a
dependency on publish and keeps only its `version`. The crate manifests
inherit with `version.workspace = true` and need no edit. Replace every
occurrence of the old version string in the root manifest, then sync the lock
file:

```bash
cargo update --workspace
```

`weida` and `weida-openbao` are git dependencies on one commit of
`tuco86/weida` without a version until weida publishes 0.1.0-alpha.22: a
zeughaus release first pins them exactly to that crates.io release (and
kraxn's release does the same), since crates.io takes no git dependency
without a version. The kraxn crates (`kraxn`, `kraxn-fs`, `kraxn-weida`,
`iced_kraxn`) are git dependencies on one commit of `tuco86/kraxn` with the
version `0.1.0`; crates.io strips the `git` and `rev`, so a zeughaus release
needs that kraxn version on crates.io first, and the published crates
depend on it from there.

## 3. Update the CHANGELOG

- Rename `## [Unreleased]` to `## [X.Y.Z] - YYYY-MM-DD` and add a fresh empty
  `## [Unreleased]` above it.
- Add the link reference at the bottom:
  `[X.Y.Z]: https://github.com/tuco86/zeughaus/releases/tag/vX.Y.Z`

## 4. Run the local gate

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo publish --workspace --dry-run
```

The dry run packages every crate and builds it from the packaged sources
against the other packaged crates, which catches a file a crate reaches outside
its own directory and a dependency that only compiles through the workspace's
feature unification. It resolves crates that are not part of this workspace
from crates.io, so the kraxn version the root manifest names has to be
published first (step 6).

Cargo unpacks the packaged crates of that local registry into
`~/.cargo/registry/src/-<hash>/`, one directory per registry path, and never
unpacks the same version there again. A second dry run of the same `-dev`
version then builds against the sources of the first one and fails on
anything added since (an unresolved import of a new type). Remove those
directories before a repeated dry run; they hold only this workspace's
crates:

```bash
rm -rf ~/.cargo/registry/src/-*/ target/package
```

## 5. Commit and tag

```bash
git commit -am "chore(release): X.Y.Z"
git tag -a vX.Y.Z -m "Release X.Y.Z"
git push origin main vX.Y.Z
git push github main vX.Y.Z
```

The push of `vX.Y.Z` to Forgejo starts the CI's `release` channel: the four
platform archives are built, signed and kept by the CI as the `release`
channel's release (`https://10.8.0.1:7445/releases/zeughaus/release/`), and attached with
`manifest.json`, `manifest.sig` and `SHA256SUMS` to the GitHub release
`vX.Y.Z`, whose body is the `## [X.Y.Z]` section of `CHANGELOG.md` (step 3).
The job fails when the tag is not `v` plus the workspace version, so the tag
must be made on the commit that carries the release version. A version with
a `-` becomes a prerelease. A second pipeline for the same tag replaces the
release and keeps the tag. This does not publish to crates.io (step 6).

## 6. Publish

Only once the tag's pipeline has succeeded (`ci_wait` with the tag's
commit): it runs both test tiers and the doctests on every platform, and
crates.io takes no version back.

When the kraxn version the root `Cargo.toml` names is not on crates.io yet,
publish it from the kraxn repository first, before the zeughaus workspace.

Then the workspace, in dependency order:

```bash
cargo publish --workspace
```

crates.io limits how fast one account creates *new* crates (a burst of five,
then one every ten minutes); new versions of existing crates are far less
limited, so this bites on a first release and when a crate is added. A publish
that hits the limit stops with the time to retry after; continue with
`cargo publish -p <crate>` for the remaining crates, in the order the first
run printed, once that time has passed.

Publish from the release tree (version `X.Y.Z`), before step 7.

## 7. Begin the next dev cycle

Replace the release version in the root `Cargo.toml` with the next
`X.Y.Z-dev`, then:

```bash
cargo update --workspace
git commit -am "chore: begin X.Y.Z-dev development cycle"
git push origin main
git push github main
```
