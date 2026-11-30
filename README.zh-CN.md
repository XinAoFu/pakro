<p align="center">
  <img src=".github/assets/pakro-logo.svg" width="132" alt="Pakro logo">
</p>

<h1 align="center">Pakro</h1>

<p align="center">
  <b>一个共享库，管理所有项目的语言运行时与依赖包</b><br>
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
  <a href="README.md">English</a> · <b>简体中文</b>
</p>

<p align="center">
  <a href="#安装">安装</a> ·
  <a href="#快速上手">快速上手</a> ·
  <a href="#锁与更新">锁与更新</a> ·
  <a href="#python-源码构建">源码构建</a> ·
  <a href="#常用查询">常用查询</a> ·
  <a href="#删除与回收">删除与回收</a> ·
  <a href="#参与开发">参与开发</a>
</p>

---

Pakro 用**一个共享库**管理语言运行时、依赖包和项目选择。项目只保留源码和配置，相同的 Python 与兼容包由多个项目共用——不必为每个项目复制一整套解释器，也不必创建、命名、激活虚拟环境。

<p align="center">
  <img src=".github/assets/pakro-shared-library.svg" width="880" alt="一个共享库，多个项目：项目只保存 pakro.toml，相同的 Python 与兼容包在共享库中只存一份">
</p>

## 为什么是 Pakro

<table>
  <tr>
    <td width="33%" valign="top">
      <h3>🧩 一份内容，多项目共用</h3>
      <p>相同身份的 Python 与兼容包在共享库中只存一份，每个项目保留自己的依赖选择。</p>
    </td>
    <td width="33%" valign="top">
      <h3>🎯 精确且可复现</h3>
      <p>直接声明必须写完整精确版本；统一的 <code>pakro.lock</code>（<code>schema = 7</code> 分图锁）固定来源、制品与构建结果。</p>
    </td>
    <td width="33%" valign="top">
      <h3>📂 进目录即用</h3>
      <p>Shell 只需接入一次。进入目录自动选中对应 Python 和包，离开目录即撤回选择。</p>
    </td>
  </tr>
  <tr>
    <td width="33%" valign="top">
      <h3>🔍 只读查询，不偷装</h3>
      <p>进入目录和查询命令都不会下载或安装。缺什么就报告什么，由你明确执行安装。</p>
    </td>
    <td width="33%" valign="top">
      <h3>🐍 三种 CPython 来源</h3>
      <p>预编译 Python、官方源码构建与 Conda 来源，支持 Conda + PyPI 混装和受控 C/C++/Rust 扩展构建。</p>
    </td>
    <td width="33%" valign="top">
      <h3>🧹 受保护的删除</h3>
      <p>指定卸载与 <code>prune</code> 都受引用保护，仍在使用的内容不会被删；中断后再次运行即可清理。</p>
    </td>
  </tr>
</table>

> [!NOTE]
> **当前版本 `v0.1.0`**：macOS Apple Silicon（`arm64`）的 CPython 阶段发行版，实现精确安装、目录选用、多项目共享依赖、统一精确锁、显式更新和项目关联管理。目标平台为 macOS 与 Linux，语言按 Python → Java → Node 的顺序推进。

## 安装

### 🍺 Homebrew（推荐）

```sh
brew install XinAoFu/tap/pakro
```

<details>
<summary>也可以先添加 Tap 再安装</summary>

```sh
brew tap XinAoFu/tap
brew install pakro
```

</details>

<details>
<summary>📦 通过 GitHub Release 预编译包安装</summary>

从 [Releases](https://github.com/XinAoFu/pakro/releases) 下载 `pakro-v0.1.0-macos-arm64.tar.gz`，解压并将 `pakro` 放入 `PATH`（如 `~/.local/bin/pakro`）：

```sh
tar -xzf pakro-v0.1.0-macos-arm64.tar.gz
install -m 755 pakro-v0.1.0-macos-arm64/pakro ~/.local/bin/pakro
```

</details>

### 🐚 Shell 接入

在 Zsh 启动配置（`~/.zshrc`）中加入一次：

```sh
eval "$(pakro activate zsh)"
```

Bash 使用 `pakro activate bash`。

> [!TIP]
> 这是一次性的 Shell 接入，**不是**每个项目都要创建或激活一套虚拟环境。

## 快速上手

开发者手动维护 Pakro 配置，Pakro 负责读取、校验、安装和选用。用户项目的 `pyproject.toml` 与 `requirements.txt` 不作为依赖来源；第三方包自身的依赖和构建说明仍会读取。

**① 编写 `pakro.toml`**

在项目目录手动编写 `pakro.toml`。下面展示配置格式，实际版本必须有匹配当前平台的制品；有多个发行 build 时需明确 build：

```toml
[tools]
python = "3.13.16+20261013"

[packages."python@3.13.16+20261013"]
idna = "3.10"
```

**② 显式安装**

```sh
pakro install
# 或只安装项目声明的 Python 依赖：
pakro deps install python
```

**③ 进入目录直接使用**

安装成功后，目录接入会选中对应 Python 和包，可以正常执行 `python` 或包提供的命令。进入目录只选用已有内容，缺项需要你明确执行安装。

<details>
<summary>📝 包声明的表形式、extras 与 marker</summary>

包声明也可以使用表形式：

```toml
idna = { version = "3.10", source = "pypi", marker = "python_version >= '3.13'" }
```

- `extras` 可列出包的可选功能；
- `marker` 按实际选用的 CPython 判断，未生效的声明仍保留在锁的意图中；
- 直接版本必须精确。

</details>

## 锁与更新

首次受支持安装生成统一的 `pakro.lock`；已有完整锁按原精确结果恢复，不重新挑版本。

| 场景 | 命令 | 行为 |
| --- | --- | --- |
| 首次安装 | `pakro install` | 求解并生成统一 `pakro.lock` |
| 已有完整锁 | `pakro install` | 按原精确结果恢复；锁与声明不匹配时保留原选择 |
| 严格恢复 | `PAKRO_LOCKED=1 pakro install` | 缺锁、锁不完整或声明不匹配时直接拒绝 |
| 预览更新 | `pakro install --update-lock --dry-run` | 展示直接声明变化、可确认的本地状态和未求解部分 |
| 执行更新 | `pakro install --update-lock` | 优先保留兼容的旧版本、来源与制品，成功后共同提交锁和项目选择 |

手动修改配置后，先预览再更新：

```sh
pakro install --update-lock --dry-run
pakro install --update-lock
```

准备失败时保留原选择。`--update-lock` 只处理当前配置，与严格锁定、临时包参数和字节码恢复互斥。

> [!WARNING]
> 损坏或不支持格式的锁会明确报错。**不要**以删除锁作为修复步骤。

## Python 源码构建

### 原生包构建

| 类型 | 支持的构建后端 |
| --- | --- |
| C / C++ | setuptools、scikit-build-core / CMake / Ninja、meson-python |
| Rust | maturin、setuptools-rust |

编译器、SDK 和系统开发库由用户准备，缺少时会列出缺项；Pakro 不调用系统包管理器补装。Rust 源码须带完整 `Cargo.lock`，Cargo 使用已核验的固定输入离线构建。

### 从官方源码构建解释器

在 `pakro.toml` 中明确选择完整版本：

```toml
[tools]
python = { version = "3.13.16", source = "source" }
```

随后仍用 `pakro install`。

<details>
<summary>🔧 指定工具链、SDK 与构建配方说明</summary>

- 工具默认从已安装程序中查找，也可在 `[settings.python.build.tools]` 指定 `cc`、`cxx`、`ar`、`linker`、`make` 等实际路径，在 `[settings.python.build]` 指定 `sdk` 或 `sysroot`。
- 源码解释器使用普通 release/GIL 配方，不默认安装 pip；当前运行时配方保留普通标准库，省略 CPython 自身回归套件和测试扩展，配方事实可在 `pakro installs ls` 中查看。
- 工具链、SDK、配方和实际输出分别进入构建记录；已有锁恢复时不静默换工具或接受不同产物。
- 构建继续受文件、网络和子进程清理边界约束。

</details>

## 常用查询

| 命令 | 用途 |
| --- | --- |
| `pakro current` | 显示当前生效和已安装的运行时版本 |
| `pakro where python` | 查看 Python 的实际安装根 |
| `pakro which python` | 查看当前 `python` 命令入口 |
| `pakro env --json` | 以 JSON 输出当前配置的环境 |
| `pakro project status` | 查看当前项目由 Pakro 管理的内容 |
| `pakro project ls` | 列出本机已登记的项目 |
| `pakro installs ls` | 查看共享库中的语言、包实例及其使用者 |

这些本地查询不会偷偷下载或安装。语言存在不代表项目全部包都已就绪。

### 查询远端版本

明确指定包名和来源：

```sh
pakro ls-remote --package requests --source pypi
pakro ls-remote --package numpy --source conda --channel conda-forge
```

查询只读取来源元数据，不下载包或修改项目。Conda 默认查询已配置的渠道，也可用 `--channel` 限定其中一个；结果覆盖当前平台和 `noarch`。加 `--json` 可获得结构化结果。

> [!NOTE]
> Pakro 不设独立离线模式：本地已有则直接复用，需要联网但无网络时会如实报错。

## 删除与回收

指定卸载和 `prune` 共用同一删除机制，按本机共享库、清单和当前项目登记工作，不要求当前项目配置可读；根级 `-n` 同样只预览。

### 卸载指定对象

只删除明确指定的安装对象，先预览、确认后去掉 `--dry-run` 再执行：

```sh
pakro uninstall python@3.13.16 --dry-run
pakro uninstall --package 'python@3.13.16+idna@3.10' --dry-run
```

目标有多个实例时需使用 `pakro installs ls` 提供的完整 `--instance`；仍被项目、依赖或在途操作使用时拒绝删除。

### 解除项目登记

离开目录只撤回终端选择。要解除不再使用的项目，从 `pakro project ls` 取得其完整 ID：

```sh
project_id='替换为要解除登记的完整项目ID'
pakro project forget "$project_id" --dry-run
pakro project forget "$project_id"
```

`forget` 解除登记和关联，项目文件与共享内容继续保留；原目录已经删除也可以按 ID 操作。

> [!TIP]
> 移动项目时，先在新路径成功安装或选用，再 `forget` 旧 ID。

### 回收不再使用的内容

```sh
pakro prune --dry-run
pakro prune
```

- 仍被引用的内容正常保留；正在使用、待恢复、损坏或无法确定状态的内容会说明原因。
- 普通安装不会自动回收；下载缓存继续由缓存命令管理。
- 删除中断后，残留对象保持不可用，项目不会选用它们；指定卸载中断留下的内容同样**再次运行 `pakro prune`** 即可清理。
- 重新安装同一个对象前，需要先清理其删除残留。清理不会误删仍被引用的对象或不受管的未知目录。

## 参与开发

从本地源码自行编译发行版：

```sh
cargo build --profile serious -p pakro --all-features --bin pakro
./target/serious/pakro --version
```

日常开发检查直接使用 Cargo：

```sh
cargo check --workspace --all-features --all-targets
cargo test --workspace --exclude pakro --all-features
cargo fmt --all -- --check
```

<details>
<summary>🗂️ 项目结构</summary>

| 路径 | 内容 |
| --- | --- |
| `src/` | 程序入口、配置、三库和核心程序 |
| `cli/` | 命令、Shell 接入和终端输出 |
| `runtimes/` | Python 运行时获取、源码编译与版本适配 |
| `packages/` | PyPI / Conda 包来源、依赖求解、原生构建与共享布局 |
| `tests/` | Python 测试素材与辅助脚本（单元与集成测试随源码位于各 crate 内） |
| `Formula/` | Homebrew 安装描述文件（`pakro.rb`） |

</details>

---

<p align="center">
  <img src=".github/assets/pakro-logo.svg" width="40" alt="">
</p>
<p align="center">
  <sub>Pakro 以 <a href="LICENSE">MIT 许可证</a> 发布 · 由 <a href="https://github.com/jdx/mise">mise</a> 的代码基础演化而来</sub>
</p>
