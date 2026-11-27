# eucli-release

`eucli-release` 是一个单二进制 Rust CLI：**事务化 GitHub Release 发布 + 静态 JSON 索引仓库维护**，构建在本机 `gh`（GitHub CLI）之上。

它 **100% 业务无关**：代码里没有任何 FastWindow、`fw-app.json`、Tauri 或 ZIP 解包逻辑。领域工具负责自己准备/校验产物与 JSON 条目，再调用 `eucli-release` 作为通用发布事务引擎。

---

## 特性

- **纯便携配置**：`config.toml` 就放在可执行文件旁边，无 `%APPDATA%`、无环境变量目录。
- **Release 仓库 / Index 仓库可分离**：可以是同一个仓库，也可以是两个不同仓库。
- **两种索引模式**：
  - `aggregate-array` — 维护单个 JSON 文件里的一个数组（如 `catalog.json` 的 `apps`）。
  - `per-item-file` — 每个条目一个 JSON 文件（如 `manifests/{id}.json`）。
  - `none` — 只发 Release，不碰任何索引。
- **事务语义**：先本地校验 + 远端索引预检，再上传 Release；索引写入永久失败时自动回滚已上传的 Release / 资产。
- **409 冲突重试**：索引写入遇到并发冲突时重新拉取、重新校验并重算文档（最多 3 次）。
- **多资产**：一条 Release 支持上传一个或多个资产文件。
- **条目模板**：用 `--entry` / `--entry-json` 提供任意 JSON 结构，通过 `{{...}}` 占位符注入发布事实。
- **纯只读检查**：`index show` 可在不修改任何内容的前提下查看远端索引。

---

## 安装

```powershell
cargo install --path .
```

安装后即可使用 `eucli-release`（Windows 下为 `eucli-release.exe`）。

## 前置条件：`gh`

所有命令（除 `target` 管理）都通过本机 `gh` 执行，需要先完成一次登录：

```powershell
gh auth login
gh auth status   # 确认已登录
```

- `gh` 在主程序启动时会自动从 `PATH` 查找（Windows 下会依次探测 `.exe` → `.cmd` → `.bat`，兼容 Scoop / npm 生成的 shim）。
- 测试或特殊安装场景可用环境变量 `EUCLI_RELEASE_GH_BIN` 指定 `gh` 可执行文件路径。

---

## 配置：纯便携 `config.toml`

配置文件解析优先级：

1. 全局参数 `--config <PATH>`
2. `<可执行文件所在目录>/config.toml`

```toml
default_target = "fast-window"

# 模式 A：单文件聚合数组（同一个 release / index 仓库）
[targets.fast-window]
release_owner = "noelle-silva"
release_repo = "fast-window-plugins-download"
tag_template = "v{id}-{version}"
index_owner = "noelle-silva"
index_repo = "fast-window-plugins-download"
index_branch = "main"
index_mode = "aggregate-array"
index_file = "catalog.json"
array_field = "apps"
id_field = "id"
version_field = "version"
sort_by = "name"
timestamp_field = "generatedAt"
require_existing_index = true

# 模式 B：每条目一个文件（release / index 分离仓库）
[targets.my-tools]
release_owner = "noelle-silva"
release_repo = "my-tools-releases"
tag_template = "{id}-v{version}"
index_owner = "noelle-silva"
index_repo = "eucli-index"
index_branch = "main"
index_mode = "per-item-file"
index_file_template = "manifests/{id}.json"
version_field = "version"
```

### 字段说明

| 字段 | 说明 |
| --- | --- |
| `release_owner` / `release_repo` | **必填**。接收 GitHub Release 与资产的目标仓库。 |
| `tag_template` | Release tag 模板，默认 `"v{id}-{version}"`，支持 `{id}`、`{version}`。 |
| `index_owner` / `index_repo` | 可选；省略时回退到 `release_owner` / `release_repo`。 |
| `index_branch` | 索引分支，默认 `"main"`。 |
| `index_mode` | `"aggregate-array"` / `"per-item-file"` / `"none"`（默认 `"none"`）。 |
| `index_file` | `aggregate-array` 必填，单文件索引的安全相对路径。 |
| `index_file_template` | `per-item-file` 必填，必须包含 `{id}`，渲染结果必须是安全相对路径。 |
| `array_field` | `aggregate-array` 的数组字段名，默认 `"items"`。 |
| `id_field` | 条目标识字段，默认 `"id"`。 |
| `version_field` | 可选，默认 `Some("version")`。启用时强制严格递增 SemVer（`new > existing`）；`--force` 只允许覆盖同名资产，**不允许**索引版本静默降级。 |
| `sort_by` | `aggregate-array` 排序字段（升序），缺省回退 `id_field`。 |
| `timestamp_field` | `aggregate-array` 每次写入时刷新的时间戳字段（RFC 3339 UTC）。 |
| `require_existing_index` | `true` 时，`aggregate-array` 远端索引 404 不会自动新建空文件，而是直接报错。 |

---

## 命令一览

```text
eucli-release [--config <PATH>] [--target <NAME>] <COMMAND>

  target list [--json]
  target show [NAME] [--json]
  target add <NAME> --release-repo <owner/repo> [...]
  target remove <NAME>
  target set-default <NAME>

  publish   --id <ID> --version <X.Y.Z> --asset <FILE>... [...]
  unpublish --id <ID> [...]
  index show [--id <ID>] [--json]
```

### `target`

```powershell
# 模式 A：单文件聚合索引
eucli-release target add fast-window `
    --release-repo noelle-silva/fast-window-plugins-download `
    --index-mode aggregate-array `
    --index-file catalog.json `
    --array-field apps `
    --sort-by name `
    --timestamp-field generatedAt `
    --require-existing-index `
    --default

# 模式 B：每条目一个文件，索引仓库与 release 仓库分离
eucli-release target add my-tools `
    --release-repo noelle-silva/my-tools-releases `
    --index-repo noelle-silva/eucli-index `
    --index-mode per-item-file `
    --index-file-template "manifests/{id}.json" `
    --tag-template "{id}-v{version}"
```

`target add` 完整参数：

```text
--release-repo <owner/repo>          必填
--index-repo <owner/repo>            可选（默认同 release repo）
--index-branch <branch>              默认 main
--index-mode aggregate-array|per-item-file|none   默认 none
--index-file <path>                  aggregate-array 必填
--index-file-template <tpl>          per-item-file 必填（需含 {id}）
--array-field <field>                默认 items
--id-field <field>                   默认 id
--version-field <field|none>         默认 version；none 关闭版本策略
--sort-by <field>
--timestamp-field <field>
--require-existing-index
--tag-template <tpl>                 默认 v{id}-{version}
--default
```

```powershell
eucli-release target list [--json]
eucli-release target show [NAME] [--json]
eucli-release target set-default <NAME>
eucli-release target remove <NAME>
```

### `publish`

```powershell
eucli-release publish --id <ID> --version <X.Y.Z> --asset <FILE>... `
    [--entry <JSON_FILE> | --entry-json <JSON>] `
    [--name <NAME>] [--description <DESC>] `
    [--release-repo <owner/repo>] [--index-repo <owner/repo>] `
    [--index-branch <BRANCH>] [--tag <TAG>] `
    [--no-index] [--force] [--dry-run] [--json]
```

- `--asset` 可重复，至少一个；同名资产会被拒绝。
- `--entry` / `--entry-json` 互斥，二者都不给时使用内置默认条目。
- `--no-index` 强制跳过索引更新（即使目标配置了索引）。
- `--force` 覆盖已存在的同名 Release 资产。
- `--dry-run` 完成全部校验与索引预检，但 **不会写 GitHub**。

**无配置目标时的临时发布**：不配置 `config.toml` 也能直接对某个仓库发 Release：

```powershell
eucli-release publish --id tool --version 1.0.0 --asset .\tool.zip `
    --release-repo acme/tools --no-index
```

- 临时模式只支持 `index_mode = none`；若在无目标的情况下单独给 `--index-repo`，会明确报错（无法推断索引模式）。
- 临时模式与 `--no-index` 同时给 `--index-repo` 也会报错。

### `--entry` 占位符参考

`--entry` / `--entry-json` 传入任意 JSON，字符串值中的占位符会被替换：

| 占位符 | 取值 |
| --- | --- |
| `{{id}}` | 条目 id |
| `{{version}}` | 版本 |
| `{{tag}}` | Release tag |
| `{{releaseUrl}}` | Release 页面 URL |
| `{{generatedAt}}` | 生成时间（RFC 3339 UTC） |
| `{{downloadUrl}}` | 首个资产的下载地址 |
| `{{sha256}}` | 首个资产的 SHA-256 |
| `{{fileName}}` | 首个资产的文件名 |
| `{{sizeBytes}}` | 首个资产大小；**整个字符串**恰好是该占位符时输出 JSON 整数 |
| `{{assets[0].downloadUrl}}` 等 | 指定下标的资产字段（`downloadUrl` / `sha256` / `fileName` / `name` / `sizeBytes`） |
| `{{assets}}` | **整个字符串**恰好为该占位符时，输出全部资产数组 `[{ name, downloadUrl, sha256, sizeBytes }]` |

已知但无法解析（如越界下标、没有资产）的占位符会直接报错，不会被静默保留。

示例（FastWindow 风格的结构，同时保留其它兄弟字段）：

```json
{
  "id": "{{id}}",
  "name": "Fast Window",
  "version": "{{version}}",
  "updatedAt": "{{generatedAt}}",
  "platforms": {
    "windows": {
      "downloadUrl": "{{downloadUrl}}",
      "sha256": "{{sha256}}",
      "sizeBytes": "{{sizeBytes}}"
    }
  }
}
```

> `aggregate-array` 模式只替换数组里的**这一条**，索引文件中其它顶层字段（如 `catalogVersion`、`host`、`plugins`）会原样保留。

### `unpublish`

```powershell
eucli-release unpublish --id <ID> `
    [--index-repo <owner/repo>] [--index-branch <BRANCH>] `
    [--dry-run] [--json]
```

- `aggregate-array`：从数组中移除该条目并写回（409 重试）。
- `per-item-file`：通过 Contents API 删除该条目对应的 JSON 文件（409 重试）。
- `--dry-run` 只报告将被移除的条目。

### `index show`

```powershell
eucli-release index show [--id <ID>] [--json]
```

- 只读，不修改任何远端内容。
- `aggregate-array`：不给 `--id` 时摘要列出全部条目；给 `--id` 时输出该条目 JSON。
- `per-item-file`：必须给 `--id`。

---

## 事务与版本策略

1. 本地校验 `id` / `version` / 资产文件（存在、非空、文件名不重复）。
2. `gh auth status` 检查登录态。
3. **上传前预检远端索引**：读取现有索引并执行 SemVer 策略（拒绝同版本覆盖与降级）。
4. 上传 Release 及全部资产；资产冲突且未加 `--force` 时拒绝。
5. 写入索引（`aggregate-array` 或 `per-item-file`），遇到 `409 Conflict` 重新拉取 + 重算，最多 3 次。
6. 索引永久失败时回滚本次上传的 Release / 资产；回滚也失败时同时报告两个错误。

---

## 退出码

| 退出码 | 含义 |
| --- | --- |
| `0` | 成功 |
| `1` | 执行失败（校验、配置、GitHub、索引等） |
| `2` | 命令行参数错误（由 `clap` 产生） |

## 验证

```powershell
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```
