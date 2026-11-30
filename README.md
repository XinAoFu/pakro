<p align="center">
  <img src=".github/assets/pakro-logo.svg" width="132" alt="Pakro logo">
</p>

<h1 align="center">Pakro</h1>

<p align="center">
  <b>One shared library for every project's language runtimes and packages</b><br>
  <sub>Shared runtimes &amp; packages for every project — no per-project virtualenvs.</sub>
</p>

<p align="center">
  <a href="https://github.com/XinAoFu/pakro/releases"><img src="https://img.shields.io/github/v/release/XinAoFu/pakro?style=flat-square&color=F59E0B&label=release" alt="Release"></a>
  <img src="https://img.shields.io/badge/platform-macOS%20arm64-818CF8?style=flat-square&logo=apple&logoColor=white" alt="Platform">
  <img src="https://img.shields.io/badge/CPython-prebuilt%20%C2%B7%20source%20%C2%B7%20conda-22D3EE?style=flat-square&logo=python&logoColor=white" alt="CPython">
  <a href="https://github.com/XinAoFu/homebrew-tap"><img src="https://img.shields.io/badge/brew-XinAoFu%2Ftap-FBBF24?style=flat-square&logo=homebrew&logoColor=white" alt="Homebrew"></a>
  <img src="https://img.shields.io/badge/built%20with-Rust-B7410E?style=flat-square&logo=rust&logoColor=white" alt="Rust">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-64748B?style=flat-square" alt="MIT License"></a>
</p>

<p align="center">
  <b>English</b> · <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#locks-and-updates">Locks &amp; updates</a> ·
  <a href="#building-python-from-source">Source builds</a> ·
  <a href="#common-queries">Queries</a> ·
  <a href="#removal-and-cleanup">Removal &amp; cleanup</a> ·
  <a href="#contributing">Contributing</a>
</p>

---

Pakro manages language runtimes, dependency packages and project selections with **one shared library**. Projects keep only their source code and configuration, while identical Pythons and compatible packages are shared across projects — no full interpreter copied into every project, and no virtual environments to create, name or activate.

<p align="center">
  <img src=".github/assets/pakro-shared-library-en.svg" width="880" alt="One shared library, many projects: projects keep only pakro.toml, identical Pythons and compatible packages are stored once in the shared library">
</p>

## Why Pakro

<table>
  <tr>
    <td width="33%" valign="top">
      <h3>🧩 One copy, many projects</h3>
      <p>A Python or compatible package with the same identity is stored once in the shared library; every project keeps its own dependency selection.</p>
    </td>
    <td width="33%" valign="top">
      <h3>🎯 Exact and reproducible</h3>
      <p>Direct declarations must use full exact versions; a unified <code>pakro.lock</code> (<code>schema = 7</code> split-graph lock) pins sources, artifacts and build results.</p>
    </td>
    <td width="33%" valign="top">
      <h3>📂 Just cd in</h3>
      <p>Hook up your shell once. Entering a directory selects its Python and packages; leaving it withdraws the selection.</p>
    </td>
  </tr>
  <tr>
    <td width="33%" valign="top">
      <h3>🔍 Read-only queries</h3>
      <p>Entering directories and running queries never downloads or installs anything. Pakro reports what is missing and you install it explicitly.</p>
    </td>
    <td width="33%" valign="top">
      <h3>🐍 Three CPython sources</h3>
      <p>Prebuilt Python, official source builds and Conda, with Conda + PyPI mixed installs and controlled C/C++/Rust extension builds.</p>
    </td>
    <td width="33%" valign="top">
      <h3>🧹 Protected removal</h3>
      <p>Targeted uninstall and <code>prune</code> are both reference-protected, so content still in use is never deleted; after an interruption, just run it again.</p>
    </td>
  </tr>
</table>

> [!NOTE]
> **Current release `v0.1.0`**: the CPython-stage release for macOS Apple Silicon (`arm64`), providing exact installs, directory activation, dependencies shared across projects, a unified exact lock, explicit updates and project association management. Target platforms are macOS and Linux; languages are added in the order Python → Java → Node.

## Install

### 🍺 Homebrew (recommended)

```sh
brew install XinAoFu/tap/pakro
```

<details>
<summary>Or add the tap first, then install</summary>

```sh
brew tap XinAoFu/tap
brew install pakro
```

</details>

<details>
<summary>📦 Install the prebuilt GitHub Release archive</summary>

Download `pakro-v0.1.0-macos-arm64.tar.gz` from [Releases](https://github.com/XinAoFu/pakro/releases), extract it and put `pakro` on your `PATH` (e.g. `~/.local/bin/pakro`):

```sh
tar -xzf pakro-v0.1.0-macos-arm64.tar.gz
install -m 755 pakro-v0.1.0-macos-arm64/pakro ~/.local/bin/pakro
```

</details>

### 🐚 Shell integration

Add this once to your Zsh startup file (`~/.zshrc`):

```sh
eval "$(pakro activate zsh)"
```

For Bash, use `pakro activate bash`.

> [!TIP]
> This is a one-time shell integration, **not** a virtual environment you create or activate for every project.

## Quick start

Developers maintain the Pakro configuration by hand; Pakro reads, validates, installs and selects. A project's own `pyproject.toml` and `requirements.txt` are not used as dependency sources, though third-party packages' own dependency and build metadata is still read.

**① Write `pakro.toml`**

Write `pakro.toml` by hand in the project directory. The example below shows the format; the actual version must have an artifact for the current platform, and when several release builds exist the build must be stated explicitly:

```toml
[tools]
python = "3.13.16+20261013"

[packages."python@3.13.16+20261013"]
idna = "3.10"
```

**② Install explicitly**

```sh
pakro install
# or install only the project's declared Python dependencies:
pakro deps install python
```

**③ Enter the directory and go**

After a successful install, the shell integration selects the matching Python and packages, so `python` and package-provided commands just work. Entering a directory only selects what is already installed; anything missing must be installed explicitly.

<details>
<summary>📝 Table-form declarations, extras and markers</summary>

Package declarations can also use table form:

```toml
idna = { version = "3.10", source = "pypi", marker = "python_version >= '3.13'" }
```

- `extras` lists optional features of the package;
- `marker` is evaluated against the CPython actually selected; inactive declarations are still kept in the lock's intent;
- direct versions must be exact.

</details>

## Locks and updates

The first supported install creates a unified `pakro.lock`; an existing complete lock is restored to its exact original result without picking new versions.

| Scenario | Command | Behavior |
| --- | --- | --- |
| First install | `pakro install` | Resolves and writes a unified `pakro.lock` |
| Complete lock exists | `pakro install` | Restores the exact original result; keeps the original selection if lock and declarations disagree |
| Strict restore | `PAKRO_LOCKED=1 pakro install` | Refuses when the lock is missing, incomplete or does not match the declarations |
| Preview update | `pakro install --update-lock --dry-run` | Shows changes to direct declarations, confirmable local state and unresolved parts |
| Apply update | `pakro install --update-lock` | Prefers compatible existing versions, sources and artifacts; commits lock and project selection together on success |

After editing the configuration by hand, preview first, then update:

```sh
pakro install --update-lock --dry-run
pakro install --update-lock
```

If preparation fails, the original selection is kept. `--update-lock` only handles the current configuration and is mutually exclusive with strict locking, ad-hoc package arguments and bytecode recovery.

> [!WARNING]
> A corrupted or unsupported lock format is reported as an error. **Do not** delete the lock as a fix.

## Building Python from source

### Native package builds

| Kind | Supported build backends |
| --- | --- |
| C / C++ | setuptools, scikit-build-core / CMake / Ninja, meson-python |
| Rust | maturin, setuptools-rust |

Compilers, SDKs and system development libraries are provided by the user; missing items are listed. Pakro never calls a system package manager to install them. Rust sources must ship a complete `Cargo.lock`, and Cargo builds offline from verified, pinned inputs.

### Building the interpreter from official sources

Select a full version explicitly in `pakro.toml`:

```toml
[tools]
python = { version = "3.13.16", source = "source" }
```

Then run `pakro install` as usual.

<details>
<summary>🔧 Toolchain, SDK and build recipe details</summary>

- Tools are looked up among installed programs by default; you can also set actual paths for `cc`, `cxx`, `ar`, `linker`, `make` and so on in `[settings.python.build.tools]`, and `sdk` or `sysroot` in `[settings.python.build]`.
- Source interpreters use a plain release/GIL recipe and do not install pip by default; the current runtime recipe keeps the normal standard library but omits CPython's own regression suite and test extensions. Recipe facts are shown by `pakro installs ls`.
- Toolchain, SDK, recipe and actual output are each recorded in the build record; restoring from an existing lock never silently swaps tools or accepts different artifacts.
- Builds remain bound by file, network and subprocess cleanup boundaries.

</details>

## Common queries

| Command | Purpose |
| --- | --- |
| `pakro current` | Show the active and installed runtime versions |
| `pakro where python` | Show Python's actual install root |
| `pakro which python` | Show the current `python` command entry point |
| `pakro env --json` | Print the current configuration's environment as JSON |
| `pakro project status` | Show what Pakro manages for the current project |
| `pakro project ls` | List projects registered on this machine |
| `pakro installs ls` | List language and package instances in the shared library and their users |

These local queries never download or install anything behind your back. A language being present does not mean all of the project's packages are ready.

### Querying remote versions

Specify the package name and source explicitly:

```sh
pakro ls-remote --package requests --source pypi
pakro ls-remote --package numpy --source conda --channel conda-forge
```

Queries only read source metadata; they do not download packages or modify the project. Conda queries the configured channels by default, or a single one via `--channel`; results cover the current platform and `noarch`. Add `--json` for structured output.

> [!NOTE]
> Pakro has no separate offline mode: anything already present locally is reused, and when the network is needed but unavailable, the error is reported as is.

## Removal and cleanup

Targeted uninstall and `prune` share the same removal mechanism. They work from the local shared library, manifests and current project registrations, and do not require the current project's configuration to be readable; the root-level `-n` flag also previews only.

### Uninstalling a specific object

Only explicitly specified install objects are removed. Preview first, then drop `--dry-run` to execute:

```sh
pakro uninstall python@3.13.16 --dry-run
pakro uninstall --package 'python@3.13.16+idna@3.10' --dry-run
```

When the target has several instances, use the full `--instance` shown by `pakro installs ls`; removal is refused while it is still used by a project, a dependency or an in-flight operation.

### Forgetting a project

Leaving a directory only withdraws the shell selection. To release a project you no longer use, get its full ID from `pakro project ls`:

```sh
project_id='replace-with-the-full-project-id'
pakro project forget "$project_id" --dry-run
pakro project forget "$project_id"
```

`forget` releases the registration and associations while project files and shared content stay in place; it works by ID even if the original directory has already been deleted.

> [!TIP]
> When moving a project, first install or select it successfully at the new path, then `forget` the old ID.

### Reclaiming unused content

```sh
pakro prune --dry-run
pakro prune
```

- Content that is still referenced is kept; content that is in use, pending recovery, corrupted or of undeterminable state is reported with a reason.
- Regular installs never reclaim automatically; the download cache is managed by the cache commands.
- After an interrupted removal, leftover objects stay unusable and projects will not select them; leftovers from an interrupted targeted uninstall are likewise cleaned by **running `pakro prune` again**.
- Before reinstalling the same object, its removal leftovers must be cleaned first. Cleanup never deletes objects still referenced or unknown, unmanaged directories.

## Contributing

Build a release binary from local sources:

```sh
cargo build --profile serious -p pakro --all-features --bin pakro
./target/serious/pakro --version
```

Use Cargo directly for day-to-day checks:

```sh
cargo check --workspace --all-features --all-targets
cargo test --workspace --exclude pakro --all-features
cargo fmt --all -- --check
```

<details>
<summary>🗂️ Project layout</summary>

| Path | Contents |
| --- | --- |
| `src/` | Program entry, configuration, the three libraries and core programs |
| `cli/` | Commands, shell integration and terminal output |
| `runtimes/` | Python runtime acquisition, source builds and version adaptation |
| `packages/` | PyPI / Conda package sources, dependency resolution, native builds and shared layouts |
| `tests/` | Python test fixtures and helper scripts (unit and integration tests live alongside the source in each crate) |
| `Formula/` | Homebrew formula (`pakro.rb`) |

</details>

---

<p align="center">
  <img src=".github/assets/pakro-logo.svg" width="40" alt="">
</p>
<p align="center">
  <sub>Pakro is released under the <a href="LICENSE">MIT License</a> · evolved from the <a href="https://github.com/jdx/mise">mise</a> codebase</sub>
</p>
