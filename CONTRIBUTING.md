# Contributing to NGM Desktop

Bug reports, ideas and pull requests are welcome.

## Reporting and asking

- Bugs and ideas: [open an issue](https://github.com/keasbeexd/ngm-desktop/issues/new/choose).
- Questions and help: the [Discord](https://discord.gg/BCnPbyBSyb).
- Security problems: follow the [security policy](SECURITY.md) and report them privately, not in a public issue.

## Building

Needs Rust (the version in `rust-toolchain.toml`) and Node.js, plus on Linux the WebKitGTK 4.1, GTK 3, librsvg and an AppIndicator library. See [Building](README.md#building) in the README.

```
npm install
npm run dev
```

## Before you open a pull request

CI runs these on every pull request, so run them first:

```
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

(Run them in `src-tauri/`.) The app's window is plain HTML, CSS and JavaScript in `src/`, with no framework.

## Pull requests

- Open the pull request against `main`, one change per pull request, and say what it does and how you tried it.
- For larger changes, open an issue first so we can agree on the approach.
- Keep what the app touches small and honest: the [README](README.md#what-it-touches) lists what it reads, writes and talks to. A change that adds to that list needs to say so, and update the README.
- Update the docs in the same pull request: the README and the [CHANGELOG](CHANGELOG.md) for anything users can see.
- The code is under the [PolyForm Shield License 1.0.0](LICENSE). By contributing you agree your change is under the same license.

## Behavior

Be kind and assume good faith. See the [code of conduct](CODE_OF_CONDUCT.md).
