# eucli-release

`eucli-release` 是一个单二进制 Rust CLI，用于**多目标 GitHub Release 发布与静态 JSON 目录仓库维护**，构建在本机 `gh`（GitHub CLI）之上。

它同时承载 FastWindow 应用商店的领域规则：`fw-app.json` 清单校验、商店包（ZIP / 展开目录）打包、离线校验、catalog v2 目录结构与 Tauri 前端/Rust 依赖一致性检查。所有 GitHub 交互都经由 `gh`，本工具不自行持有任何 Token。

---

## 安装

```powershell
cargo install --path .
```

安装后可直接使用 `eucli-release`（Windows 下为 `eucli-release.exe`）。

## 前置条件：`gh`

所有发布、下架命令都通过本机 `gh` 执行，需要先完成一次登录：

```powershell
gh auth login
gh auth status   # 确认已登录
```

`pack`、`verify`、`check-deps` 完全离线，不需要 `gh`。

---

## 配置：多目标 `config.toml`

配置文件按以下优先级解析：

1. `--config <PATH>`
2. 环境变量 `EUCLI_RELEASE_CONFIG`
3. `<config_dir>/config.toml`，其中 `<config_dir>` 为 `EUCLI_RELEASE_CONFIG_DIR`，否则 `dirs::config_dir()/eucli-release`

```toml
default_target = "fast-window"

[targets.fast-window]
owner = "noelle-silva"
repo = "fast-window-plugins-download"
branch = "main"
catalog_file = "catalog.json"
catalog_format = "fast-window-v2"   # 或 generic-v1
tag_template = "v{id}-{version}"

[targets.my-tools]
owner = "noelle-silva"
repo = "my-tools-releases"
branch = "main"
catalog_file = "releases.json"
catalog_format = "generic-v1"
tag_template = "{id}-v{version}"
```

- `tag_template` 支持 `{id}` 与 `{version}` 占位符。
- 全局 `--target <NAME>` 选择目标；省略时使用 `default_target`，仅有一个目标时自动选中。

### 目标管理

```powershell
eucli-release target add fast-window --owner noelle-silva --repo fast-window-plugins-download
eucli-release target add my-tools --owner noelle-silva --repo my-tools-releases `
    --format generic-v1 --catalog-file releases.json --tag-template "{id}-v{version}" --default
eucli-release target list [--json]
eucli-release target show [NAME] [--json]
eucli-release target set-default <NAME>
eucli-release target remove <NAME>
```

---

## FastWindow 发布流程

1. **打包**：把构建产出的原始 ZIP 转成商店包（补 `assets/<icon>`、写入带具体版本的 `fw-app.json`）。

   ```powershell
   eucli-release pack --app-dir <APP_DIR> --input <RAW_ZIP> [--form archive|exploded] [--out-dir <DIR>] [--json]
   ```

   默认输出到 `<protocol_dir>/dist/<RAW_ZIP 文件名>`；`--form exploded` 会覆盖式展开到 `--out-dir` 并保留无关文件。

2. **离线校验**：确认商店包与源清单、图标、入口程序、保留目录完全一致。

   ```powershell
   eucli-release verify (--app-dir <APP_DIR> | --app <ID>) [--zip <ZIP>] [--catalog <LOCAL_CATALOG>] [--json]
   ```

   省略 `--zip` 时取 `dist/` 下最新修改的成品；`--catalog` 额外比对本地目录条目版本与 sha256。

3. **发布**：先离线校验，通过后才上传 Release 资产并写回远端目录。

   ```powershell
   eucli-release publish --app-dir <APP_DIR> [--zip <ZIP>] [--force] [--dry-run] [--json]
   eucli-release publish --app <ID> [--force] [--dry-run] [--json]
   ```

   - `--dry-run` 只做完整校验与版本策略检查，不触碰 GitHub。
   - 版本策略：同一 app 的版本必须严格递增，已发布版本禁止覆盖。
   - 目录写回遇到 `409 Conflict` 会自动重取-重算-重试（最多 3 次）；若最终失败，本次上传的 Release/资产会被回滚。

### Generic 发布流程

任意仓库的任意产物（不要求 FastWindow 清单）可发布到 `generic-v1` 目标：

```powershell
eucli-release publish --id <ID> --version <X.Y.Z> --file <FILE> `
    [--name <NAME>] [--description <DESC>] [--platform <PLATFORM>] [--force] [--dry-run] [--json]
```

- 首次发布而远端目录不存在时，会自动以空 `generic-v1` 目录起步。
- 版本策略与回滚语义和 FastWindow 一致。

---

## 下架

```powershell
eucli-release unpublish (--id <ID> | --app-dir <APP_DIR> | --app <ID>) [--dry-run] [--json]
```

`--app-dir` / `--app` 会读取清单里的 app id；`--dry-run` 只报告将被移除的条目。

## 依赖一致性检查

```powershell
eucli-release check-deps (--app-dir <APP_DIR> | --registry <PATH>) [--json]
```

- 比对 `package.json` 中 `@tauri-apps/*` 与 `src-tauri/Cargo.lock` 对应 crate 的次版本。
- `--registry` 同时支持 `eucli-run` v1 `registry.json`（`{ "version": 1, "repos": { id: { "path": ... } } }`）与旧版 `app-registry.json`（`{ "apps": { id: path } }`）。
- 任一应用处于 `failing` 或 `unavailable` 时退出码为 `1`，否则为 `0`。

---

## 与 `eucli-run` 集成

`--app <ID>` 形式的 `publish` / `verify` / `unpublish` 会执行 `eucli-run path <ID>` 取得应用目录：

```powershell
eucli-run path my-app          # 打印 my-app 的根目录
eucli-release publish --app my-app --dry-run
```

- 通过环境变量 `EUCLI_RUN_BIN` 可替换可执行文件路径（便于测试或使用非 PATH 安装）。
- 返回的路径必须存在且为目录，否则立即报错。

---

## 退出码

| 退出码 | 含义 |
| --- | --- |
| `0` | 成功 |
| `1` | 执行失败（校验、网络、配置、依赖不一致等） |
| `2` | 命令行参数错误（由 `clap` 产生） |

## 验证

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```
