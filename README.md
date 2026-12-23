# eucli-release

`eucli-release` 是一个**彻底无状态、零记忆**的单二进制 Rust CLI：**事务化 GitHub Release 发布 + 静态 JSON 索引仓库维护**，构建在本机 `gh`（GitHub CLI）之上。

它 **100% 业务无关、100% 无本地持久化配置**：没有 `config.toml`，没有 `target` 注册表。每次调用由上层协议工具或脚本显式传入源码发布仓（`--release-repo`）、中心索引仓（`--index-repo`）与索引布局规则，引擎原样执行双仓原子事务。

---

## 核心特性

- **彻底无记忆**：零配置文件、零注册表，拷贝即用、CI 零准备。
- **源码仓自发 + 中心仓纯索引**：Release 资产发回各自源码仓，中心索引仓只存静态 JSON，下载地址自动指向源码仓 Release。
- **三种索引模式**：
  - `aggregate-array` — 维护单个 JSON 文件的数组条目，支持 `--history-field versions` 无缝保留全量历史版本列表（同时保留顶层最新字段以兼容现有商店）。
  - `aggregate-history` — 维护纯嵌套历史版本容器（如 `artifacts[].versions[]`），支持 `--scope-field key=value` 复合键与 `--item-meta-json` 外层元数据，适配多类别可扩展总索引。
  - `per-item-file` — 每个条目独立一个 JSON 文件。
- **事务语义与 409 重试**：上传前预检远端索引与 SemVer 策略；索引写回遇到并发冲突最多重试 3 次；索引永久失败时自动回滚刚上传的 Release / 资产。
- **占位符模板**：支持 `{{id}}`、`{{version}}`、`{{tag}}`、`{{releaseRepo}}`、`{{releaseRepoUrl}}`、`{{releaseUrl}}`、`{{generatedAt}}`、`{{downloadUrl}}`、`{{sha256}}`、`{{fileName}}`、`{{sizeBytes}}`、`{{assets}}`、`{{assets[N].*}}`。

---

## 命令一览

```text
eucli-release publish   --release-repo <owner/repo> --id <ID> --version <X.Y.Z> --asset <FILE>... [...]
eucli-release unpublish --index-repo <owner/repo> --index-mode <MODE> --id <ID> [--version <X.Y.Z>] [...]
eucli-release index show --index-repo <owner/repo> --index-mode <MODE> [--id <ID>] [--json] [...]
```

### 验证

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```
