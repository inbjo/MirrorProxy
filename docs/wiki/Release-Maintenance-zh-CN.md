# 发布维护者配置

本页仅供发布维护者使用。安装客户端请看[客户端安装方式](Distribution-zh-CN)。

1. 创建公开仓库 `inbjo/homebrew-tap`，默认分支使用 `main`。
2. 创建只对该仓库具有 Contents 读写权限的 fine-grained PAT，并保存为当前仓库 Actions
   Secret `HOMEBREW_TAP_TOKEN`。
3. 创建专用 APT 签名密钥，将 ASCII armored 私钥保存为 `APT_GPG_PRIVATE_KEY`；有口令时再
   设置 `APT_GPG_PASSPHRASE`。私钥不得提交到 Git。

   ```bash
   gpg --quick-generate-key "MirrorProxy APT Repository <noreply@github.com>" ed25519 sign 3y
   gpg --list-secret-keys --keyid-format=long
   gpg --armor --export-secret-keys YOUR_KEY_FINGERPRINT >mirrorproxy-apt-private.asc
   ```

   将 `mirrorproxy-apt-private.asc` 的完整内容写入 Secret 后，把该文件离线备份并从工作目录
   删除。丢失私钥会导致已添加仓库的客户端无法验证后续更新。
4. Release workflow 会把签名 APT 仓库发布到专用 `apt` 分支，仓库地址为
   `https://raw.githubusercontent.com/inbjo/MirrorProxy/apt`。
5. 首次 WinGet manifest 合入 `microsoft/winget-pkgs` 后，添加可向该仓库创建 PR 的
   `WINGET_TOKEN`，并将 Repository variable `WINGET_AUTO_SUBMIT` 设为 `true`。

   首次发布可从 GitHub Release 下载 `mirrorproxy-winget-manifests.zip`，执行
   `winget validate <manifest目录>`，然后按 `manifests/i/Inbjo/MirrorProxy/<version>` 路径
   提交到 `microsoft/winget-pkgs`。首次合入前不要启用自动提交。

推送稳定 `v*` 标签时，Release workflow 会生成包和 manifest、签名并部署 APT 仓库、更新
Homebrew Tap；WinGet 自动提交只在显式启用后运行。

## 原生 Docker 构建与缓存

Docker 的 `linux/amd64` 在 `ubuntu-24.04`、`linux/arm64` 在
`ubuntu-24.04-arm` 原生并行构建，不使用 QEMU。各架构镜像先通过入口版本、
提交标识和本地上游协议 smoke，再将摘要交给合并任务。合并后核对双架构和对应的
证明清单，并使用 GitHub OIDC 签名；发布镜像保留 SBOM 与构建来源证明。

Cargo registry、Git、target 缓存挂载通过固定提交的 cache-dance action 和
`actions/cache` 恢复与提取。键按架构隔离，并包含 Dockerfile、Cargo 锁文件/
manifest 和 npm 锁文件，使用前缀恢复兼容旧构建；不会按每次源码提交重复保存整份
依赖缓存。Cargo 仍校验源码/编译器指纹，镜像版本、提交和构建元数据仍绑定当前提交；
BuildKit 层缓存也按架构分 scope。
PR 和相关 main 推送只构建、测试，不发布；稳定标签或显式 dispatch 按摘要发布，
仅在两种架构均通过后合并标签。指定现有 digest 的 dispatch 仍可仅签名而不重建。

验证缓存改动时，应连续执行两次原生构建，检查恢复/提取日志及 Cargo 编译耗时，
并在两个 runner 上运行镜像 smoke；不能用 YAML 校验或未失效的层缓存推断提速。

### 其他工作流缓存

Release 的客户端/服务端和全部 Rust CI 作业使用固定提交、兼容 Node 24 的
Rust-cache action，复用依赖下载、依赖编译结果及已安装的 Cargo 工具。缓存键包含
编译器/工具链、manifest/锁文件、编译环境、系统、runner 架构、目标平台和构建用途。
覆盖率与 CodeQL 分析和普通编译隔离，CodeQL 仅缓存依赖；Cargo 命令、测试和审计
仍会完整执行。

CI 和 Release 各只构建一次前端。内容缓存键覆盖前端源码/配置、锁文件、精确 Node
版本、平台与构建环境；复用前校验文件哈希和完整文件清单。当前运行的共享前端制品
还记录 Git 提交，每个 Rust 消费方在嵌入前核对提交和哈希。缓存命中时仍运行单元、
工具链和浏览器测试。Release 共用一次校验后的 GeoIP 输入，发布时仅选择客户端/
服务端交付制品，内部前端与 GeoIP 共享制品不会作为 Release 附件公开。

Playwright 浏览器、npm 下载和固定校验和的 Windows Perl 归档也有缓存；仍安装
浏览器所需系统依赖并核对 Perl 哈希。真实客户端 smoke 的用户目录/缓存继续隔离，
避免缓存包内容掩盖代理回归。首次冷构建仍需填充缓存，不能承诺固定构建耗时。

## Nightly 分平台发布

每个目标单独上传 Actions 构建产物。main 上成功的目标按完成顺序依次更新 Nightly。某个平台没有执行器或构建失败时，Actions 仍显示该平台的错误，其他目标可以正常发布。下载表和 SHA256SUMS 只列出页面所示提交中已校验的包。原始附件列表可能仍有历史文件，请通过下载表选择并核验摘要。

如果该提交仍是 main 最新提交，可重新运行失败的目标。否则请重新构建最新 main，旧提交会跳过发布。拉取请求和仅验证模式不会发布。正式版本仍需完整矩阵成功后才会生成分发清单并签名。

为缓解 macOS 执行器紧缺，CI 客户端测试使用 `macos-15-intel`，Release 仅使用单台 `macos-15-intel` 交叉编译同时产出 `x86_64-apple-darwin` 和 `aarch64-apple-darwin` 客户端包，并通过 `lipo -archs` 校验架构。

## Release 下载表格

Release workflow 使用 `scripts/generate-release-body.py` 根据构建产物生成下载表。
稳定版和 Nightly 均分别展示客户端、服务端的系统与架构下载入口，以及 `SHA256SUMS`
校验链接。仅链接实际存在的压缩包和安装包，暂不支持的平台显示 `—`。
客户端表包含 Windows、macOS、Linux；服务端表仅包含 Windows、Linux。Windows 客户端提供 EXE/ZIP，Linux 客户端提供 TAR.GZ/DEB/RPM，macOS 客户端保留 TAR.GZ/Homebrew。PowerShell、Scoop 和 WinGet 均支持 x64/ARM64；WinGet 直接提交本次发布生成的完整双架构清单。
稳定版会在表格下方保留 `docs/releases/vX.Y.Z.md` 的详细说明。

手动应用详细发布说明时，请根据下载的 Release 产物生成包含表格的完整正文，再将输出
用于 `gh release edit --notes-file`。直接使用详细说明文件覆盖正文会移除下载表。
修改生成脚本不会自动变更已发布的 Release。

WinGet 清单在安装器根级保留共用的便携程序入口，并保留发布日期、Release 说明和 Wiki
元数据。每个架构声明对应的 VC++ 运行库依赖。修复已发布元数据时，使用
`MIRRORPROXY_RELEASE_DATE` 指定原始 Release 的 UTC 日期。
执行 `gh workflow run winget-validation.yml -f version=X.Y.Z`，可在临时 Windows
x64/ARM64 runner 验证已发布版本的安装、命令入口发现、版本与源列表，以及卸载。


[English](Release-Maintenance)
