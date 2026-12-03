# Releasing Rustlog

Set the version in Cargo.toml, README.md, and CHANGELOG.md and
regenerate Cargo.lock using Cargo. Push a protected `v<version>` tag for
the release commit before dispatching. Configure a tag ruleset covering
release tags and restrict tag creation and updates to release maintainers.
The workflow checks the tag, manifest, README, and changelog, and runs the
full reusable CI workflow against the same commit. [Publish workflow](workflows/publish.yml)

The default dispatch is a dry run. The workflow runs tests, verifies the
package with all features, and uploads the resulting crate as an Actions
artifact. For example, from a checkout with the release already tagged and
pushed, use `gh workflow run publish.yml --ref v0.4.0`. For a release approved
by maintainers, dispatch with `-f dry_run=false`. A live run requires the
canonical repository, a protected tag, successful CI and package checks,
and approval according to the `crates-io` environment rules. It stops if
crates.io already has the selected version.

For Trusted Publishing, configure the existing `rustlog` crate on crates.io
to accept GitHub OIDC for repository `milchinskiy/rustlog`, workflow file
`publish.yml`, and environment `crates-io`. Create that GitHub environment,
restrict deployment to release tags and configure reviewers appropriate for
the repository. The workflow exchanges its identity for a short-lived Cargo
token. [Trusted Publishing setup](https://crates.io/docs/trusted-publishing)

Where Trusted Publishing is unavailable, set the environment variable
`CRATES_IO_USE_TOKEN` as an Actions configuration variable with value
`true`, and store a crate-scoped, expiring publish token as the environment
secret `CARGO_REGISTRY_TOKEN`. The same environment protection applies.
