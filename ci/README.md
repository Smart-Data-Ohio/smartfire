# Continuous integration

Every test kept in the repository runs on pull requests that change its inputs.
There is no nightly or heavy test tier. The OAuth browser job runs one Playwright
acceptance spec against the frozen-seed Rust router with the production SPA
embedded. It runs on changes to the server, frontend, fixtures, seeds, or its CI
inputs. Older browser and messaging suites and their unused fixtures were removed.
Ordinary tests retain the frozen seeds, golden vectors and fixtures they read.

To run OAuth acceptance locally, restore the seeds and build the SPA first:

```sh
python3 parity/bin/frozen-seeds restore
pnpm --dir frontend build
SPA_DIST=frontend/dist SMARTFIRE_E2E_PORT=4398 cargo test --locked -j 4 -p campfire --bin campfire controllers::oauth_browser_tests::oauth_browser_acceptance -- --ignored --exact --nocapture
```

This explicitly selected Rust test launches Playwright and checks its exit status.
Ordinary nextest runs leave it ignored because it needs Node, Chromium, and a built
SPA. Its dedicated PR job runs it with those inputs. The test reuses `TestApp` and
the `spa_huddle_tests` serving approach. Its injected resolver and dialer route a
public CIMD hostname to the test's TLS listener on port 4398. Production's public
DNS and TLS restrictions remain in force. The same run checks the deployment
smoke script against that server using the fixture's CA certificate.

`Rust port` reports on every pull request and main push. `Rust changes` selects
Rust source, Cargo, crate, CI, static asset and fixture inputs. An unrelated PR
skips the build jobs and passes the aggregate without collecting test artifacts.
Unavailable history runs the checks. Main pushes and manual Rust dispatches run
all Rust checks.

`Rust source` resolves the tested revision once. Checkouts and artifacts use that
full SHA. Reruns restore the first attempt's pin rather than following a moved
branch. Missing or mismatched pins fail and require a new run.

Jobs that compile or test run on [Blacksmith](https://docs.blacksmith.sh/blacksmith-runners/overview)
runners, which are billed by the minute. The short jobs that select, gate or audit stay on GitHub's
free runners. So does everything that publishes, deploys or holds production credentials.
Blacksmith keeps its runners' `actions/cache` entries in its own store.

| Job | Work |
| --- | --- |
| Rust seeds | Verify the committed seeds against their manifest and schema. |
| Rust test build | Compile every ordinary workspace test once, with `ci/llvm.toml` so panic-recovery tests can unwind. Upload them as a nextest archive with the complete test list. |
| Rust tests (1/4) to (4/4) | Run the archive in four nextest partitions. These jobs compile nothing. |
| Rust clippy, binaries and doctests | Run CI helper tests, clippy, generated TypeScript checks, the production-input binary build and runnable doctests. |
| Rust port | Require all selected jobs to succeed and reconcile the shards' JUnit receipts with the complete nextest list. |

`check_gate_needs.py` rejects any Rust job outside the aggregate's dependencies.
`summarize-tests.py` requires each selected test to pass exactly once and checks
the doctest logs. The setup action restores committed seeds before app tests.
`ci/cargo.sh` uses the Dockerfile's toolchain and media libraries, one build slot
per vCPU, and the CI profile in `cargo-config.toml`. Local builds keep their normal
profile and linker. Cargo caches retain dependencies; workspace outputs are
pruned before a main push saves a new cache.

The `Toolchain image` workflow publishes
`ghcr.io/smart-data-ohio/smartfire-toolchain:<inputs-hash>` on main pushes that
touch its inputs, or a manual dispatch on main. An existing tag skips the build.
Branch dispatches cannot publish. Both the producer and `rust-setup` run
`python3 ci/toolchain-inputs.py`. It hashes the toolchain stage, its transitive
stages and referenced global arguments, the Dockerfile syntax directive, and
the contents and executable flags of local files those stages copy. Today the
only copied file is `rust-toolchain.toml`. `--files` lists context inputs. Add
new copied scripts or patches to the workflow's push paths; the CI helper test
checks that list. Unsupported COPY syntax or RUN mounts fail the hash instead
of reusing an image that may have different inputs.

The registry-prefix argument `BASE_REGISTRY` uses Docker's
[global ARG scope for FROM](https://docs.docker.com/reference/dockerfile/#understand-how-arg-and-from-interact)
and precedes the first `FROM`.
Its default is `mirror.gcr.io`; changing that default leaves the hash unchanged
because all external base images retain their exact digest pins. App-only
Dockerfile changes also leave the toolchain hash unchanged. Release publishing
passes `us-central1-docker.pkg.dev/smart-data-campfire/docker-hub` after logging
in to Artifact Registry. Dry runs use the public mirror.

Rust jobs have `packages: read`, log in with their GitHub token, resolve the
input tag to a digest and pull that digest as the local `campfire-toolchain`
image. A missing or inaccessible manifest, including a PR's new inputs before
main publishes them, selects a local build through `mirror.gcr.io`. PRs never
publish the image or save shared caches. The toolchain's old Buildx cache is
gone. Cargo dependency caches use the same toolchain hash and still save only
on main pushes; the release image keeps its separate Buildx cache.

Generated API types and embedded dist files are Rust inputs too.

The other required checks are `Frontend`, `GitHub Actions audit`,
`Huddle authorization gateway`, `Ops scripts` and `Dependency audit`. Their
jobs report on every PR and main push and skip expensive steps internally when
irrelevant. `Frontend changes` decides whether the frontend jobs run. Then these
run side by side: four Vitest shards, a job for lint, typecheck and a production
build whose dist `crates/spa` is tested with, and the production preview tests.
`Frontend` passes when all of them pass, or when all were skipped. The five
advisory e2e shards start at the same time and stay outside that gate. They use
the Vite mock server, which does not compile Rust.

Only Dependency audit has a weekly schedule in the repository-check workflow.
CodeQL runs weekly or manually. Operational backup and restore schedules remain
independent of PR tests.

Deploy checks a successful Rust main-push run before publishing a missing
immutable `rust-git-<sha>` amd64 image to Artifact Registry. It resolves that tag
to a digest for every release phase. Healthy cutovers verify the public auth
pages and built SPA assets with HTTP; a disagreement returns exit 20 and does
not restore the database.
