# Pakro

Pakro 用一个共享库管理语言运行时、依赖包和项目选择。项目保留源码和配置，相同的Python和兼容包由多个项目共用。

当前开发主线是 CPython：支持预编译 Python、官方源码构建与 Conda 来源（含 Conda + PyPI 混装与受控 C/C++/Rust 扩展构建），实现精确安装、目录选用、多项目共享依赖、统一精确锁（`schema = 7` 分图锁）、显式更新和项目关联管理。支持范围、平台证据及阶段结论以 [当前计划](docs/PLAN.md) 为准。

## 安装与 Shell 接入

### 通过 Homebrew 安装（macOS Apple Silicon，推荐）

```sh
brew tap XinAoFu/pakro https://github.com/XinAoFu/pakro
brew install pakro
```

> 若后续建立了独立 Tap 仓库 `XinAoFu/homebrew-tap`，也可直接使用 `brew install XinAoFu/tap/pakro`。

### 通过 GitHub Release 预编译包安装（macOS Apple Silicon）

从 [Releases](https://github.com/XinAoFu/pakro/releases) 下载 `pakro-v0.1.0-macos-arm64.tar.gz`，解压并将 `pakro` 放入 `PATH`（如 `~/.local/bin/pakro`）：

```sh
tar -xzf pakro-v0.1.0-macos-arm64.tar.gz
install -m 755 pakro-v0.1.0-macos-arm64/pakro ~/.local/bin/pakro
```

### Shell 接入

在 Zsh 启动配置（`~/.zshrc`）中加入一次：

```sh
eval "$(pakro activate zsh)"
```

Bash 使用 `pakro activate bash`。这是 Shell 接入，不是每个项目都要创建或激活一套虚拟环境。

## 使用逻辑

开发者手动维护 Pakro 配置，Pakro 负责读取、校验、安装和选用。用户项目的 `pyproject.toml` 与 `requirements.txt` 不作为依赖来源；第三方包自身的依赖和构建说明仍会读取。进入目录只选已有内容，缺项需要你明确执行安装。

在项目目录手动编写`pakro.toml`。下面展示配置格式，实际版本必须有匹配当前平台的制品；有多个发行build时需明确build：

```toml
[tools]
python = "3.13.16+20261013"

[packages."python@3.13.16+20261013"]
idna = "3.10"
```

显式安装配置中的Python和包：

```sh
pakro install
# 或安装项目声明的Python依赖：
pakro deps install python
```

包声明也可以使用表形式，例如`idna = {version = "3.10", source = "pypi", marker = "python_version >= '3.13'"}`。`extras`可列出包的可选功能；marker按实际选用的CPython判断，未生效声明仍保留在锁的意图中。直接版本必须精确。

安装成功后，目录接入会选中对应Python和包，可以正常执行`python`或包提供的命令。首次受支持安装生成统一`pakro.lock`；已有完整锁按原精确结果恢复，不重新挑版本。显式要求严格恢复：

```sh
PAKRO_LOCKED=1 pakro install
```

严格恢复遇到缺锁、不完整或声明不匹配时会拒绝。普通安装遇到已有锁与声明不匹配也会保留原选择。手动修改配置后，明确预览和更新：

```sh
pakro install --update-lock --dry-run
pakro install --update-lock
```

预览展示直接声明变化、可确认的本地状态和未求解部分。实际更新优先保留兼容的旧版本、来源与制品，成功后共同提交锁和项目选择；准备失败保留原选择。它只处理当前配置，与严格锁定、临时包参数和字节码恢复互斥。损坏或不支持格式的锁须明确报错，不以删除锁作为修复步骤。

## Python 源码构建

原生包构建范围为 setuptools、scikit-build-core/CMake/Ninja、meson-python，以及 maturin、setuptools-rust。编译器、SDK和系统开发库由用户准备，缺少时会列出缺项；Pakro不调用系统包管理器补装。Rust源码须带完整`Cargo.lock`，Cargo使用已核验的固定输入离线构建。

需要从官方源码构建解释器时，在`pakro.toml`中明确选择完整版本：

```toml
[tools]
python = { version = "3.13.16", source = "source" }
```

随后仍用`pakro install`。工具默认从已安装程序中查找，也可在`[settings.python.build.tools]`指定`cc`、`cxx`、`ar`、`linker`、`make`等实际路径，在`[settings.python.build]`指定`sdk`或`sysroot`。源码解释器使用普通release/GIL配方，不默认安装pip；当前运行时配方保留普通标准库，省略CPython自身回归套件和测试扩展，配方事实可在`pakro installs ls`中查看。

工具链、SDK、配方和实际输出分别进入构建记录；已有锁恢复时不静默换工具或接受不同产物。构建继续受文件、网络和子进程清理边界约束。各平台实际完成情况以PLAN为准。

## 常用查询与删除

```sh
pakro current
pakro where python
pakro which python
pakro env --json
pakro project status
pakro project ls
pakro installs ls
```

这些本地查询不会偷偷下载或安装。`where`看Python实际安装根，`which`看当前命令入口；语言存在不代表项目全部包都已就绪。

查看包的远端版本时，明确指定包名和来源：

```sh
pakro ls-remote --package requests --source pypi
pakro ls-remote --package numpy --source conda --channel conda-forge
```

查询只读取来源元数据，不下载包或修改项目。Conda 默认查询已配置的渠道，也可用 `--channel` 限定其中一个；结果覆盖当前平台和 `noarch`。加 `--json` 可获得结构化结果；Pakro 不设独立离线模式，本地已有则直接复用，需要联网但无网络时会如实报错。

只删除明确指定的安装对象，例如：

```sh
pakro uninstall python@3.13.16 --dry-run
pakro uninstall --package 'python@3.13.16+idna@3.10' --dry-run
```

预览确认后去掉`--dry-run`才执行删除。目标有多个实例时需使用`pakro installs ls`提供的完整`--instance`；仍被项目、依赖或在途操作使用时拒绝删除。

离开目录只撤回终端选择。要解除不再使用的项目，从`pakro project ls`取得其完整ID，再执行：

```sh
project_id='替换为要解除登记的完整项目ID'
pakro project forget "$project_id" --dry-run
pakro project forget "$project_id"
```

forget解除登记和关联，项目文件与共享内容继续保留；原目录已经删除也可以按ID操作。移动项目时，先在新路径成功安装或选用，再forget旧ID。

显式预览和回收确定不用的受管内容：

```sh
pakro prune --dry-run
pakro prune
```

仍被引用的内容正常保留。正在使用、待恢复、损坏或无法确定状态的内容会说明原因。普通安装不会自动回收；下载缓存继续由缓存命令管理。

删除中断后，残留对象保持不可用，项目不会选用它们。再次运行 `pakro prune` 即可清理；也可以先预览：

```sh
pakro prune --dry-run
pakro prune
```

指定卸载中断留下的内容也由 `pakro prune` 清理。重新安装同一个对象前，需要先清理其删除残留。清理不会误删仍被引用的对象或不受管的未知目录。

指定卸载和 `prune` 共用同一删除机制，按本机共享库、清单和当前项目登记工作，不要求当前项目配置可读；根级 `-n` 同样只预览。

## 从源码构建与项目文件

如需从本地源码自行编译发行版：

```sh
cargo build --profile serious -p pakro --all-features --bin pakro
./target/serious/pakro --version
```

| 路径 | 内容 |
| --- | --- |
| `src/` | 程序入口、配置、三库和核心程序 |
| `cli/` | 命令、Shell 接入和终端输出 |
| `runtimes/` | Python 运行时获取、源码编译与版本适配 |
| `packages/` | PyPI / Conda 包来源、依赖求解、原生构建与共享布局 |
| `tests/` | Python 测试素材与辅助脚本（单元与集成测试随源码位于各 crate 内） |
| `packaging/` | 工程打包与发布资源 |
| `docs/PLAN.md` | 唯一进度和实施计划 |
| `docs/执行记录.md` | 实施过程、验证结果、提交与资源处理记录 |
| `Agent/MEMORY.md` | 跨 Agent 唯一对话记忆总汇 |

日常开发检查直接使用 Cargo：

```sh
cargo check --workspace --all-features --all-targets
cargo test --workspace --exclude pakro --all-features
cargo fmt --all -- --check
```

长生命周期真实命令行验收用例（含本地离线包输入与 600 秒每组耗时上限）与实际通过结果见 [执行记录](docs/执行记录.md)，不将命令示例视为已通过结论。

架构与工作规则见 [主架构文件](docs/Pakro主架构文件与Agent规则.md)，Agent 入口见 [AGENTS.md](AGENTS.md)。Git 提交和推送分别依据用户当次明确授权。

项目使用[MIT许可证](LICENSE)。
