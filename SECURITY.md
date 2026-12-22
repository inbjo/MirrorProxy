# Security Policy / 安全策略

## Supported versions / 支持版本

Security fixes are provided for the latest released version of MirrorProxy.
Older releases should be upgraded before a report is evaluated or a fix is
applied.

MirrorProxy 仅为最新正式版本提供安全修复。报告问题或应用修复前，请先升级已停止维护的旧版本。

| Version | Supported |
| --- | --- |
| Latest release | Yes |
| Older releases | No |

## Dependency audits / 依赖审计

CI runs `cargo audit` without advisory exclusions.
CI 执行 `cargo audit`，不再忽略任何漏洞公告。

### Time dependencies / 时间依赖

As of 2026-12-22, the server uses `jiff` with bundled IANA data. Removing
`chrono-tz` resolves [RUSTSEC-2026-0555](https://rustsec.org/advisories/RUSTSEC-2026-0555.html).
The [RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543.html)
maintenance warning remains visible for `chrono` via `oauth2` and `openidconnect`.
Track [oauth2-rs#355](https://github.com/ramosbugs/oauth2-rs/pull/355) and
[openidconnect-rs#264](https://github.com/ramosbugs/openidconnect-rs/pull/264).
After upgrading both, check `cargo tree --locked -i chrono` and `cargo audit`.

2026-12-22 服务端改用 `jiff` 和内嵌的 IANA 时区数据，移除 `chrono-tz`，
解决 `RUSTSEC-2026-0555`。两个认证库仍间接引入 `chrono`，审计保留
`RUSTSEC-2026-0543` 停止维护警告。跟踪上方两个上游 PR，升级后通过
`cargo tree --locked -i chrono` 和 `cargo audit` 复核。

### RSA private-key timing / RSA 私钥运算计时

On 2026-12-22, MirrorProxy pinned [openidconnect-rs#259](https://github.com/ramosbugs/openidconnect-rs/pull/259)
at `b2ed575`, upgrading `rsa` from `0.9.10` to `0.10.0` and removing the
[RUSTSEC-2023-0071](https://rustsec.org/advisories/RUSTSEC-2023-0071.html)
exception. OIDC uses public keys to verify provider signatures. Return to a
published crate when it supports the patched RSA version.

2026-12-22 固定到上游已合并的 `openidconnect-rs` 提交 `b2ed575`，
将 `rsa` 从 `0.9.10` 升至 `0.10.0`，移除 `RUSTSEC-2023-0071` 例外。
OIDC 使用公钥验证提供方签名。待正式版支持已修复的 RSA 依赖后再切回发布版。

### Resolved OIDC curve advisories / 已解决的 OIDC 椭圆曲线告警

Resolved on 2026-11-30: upgrading `openidconnect` from `4.0.1` to `4.1.0`
updated `p256`/`p384` to `0.14.0` (`crypto-bigint 0.7.11`) and `ed25519-dalek`
to `3.0.0` (`curve25519-dalek 5.1.0`), resolving both
[RUSTSEC-2026-0387](https://github.com/rustsec/advisory-db/blob/main/crates/crypto-bigint/RUSTSEC-2026-0387.md)
and [RUSTSEC-2026-0620](https://rustsec.org/advisories/RUSTSEC-2026-0620).
`RUSTSEC-2026-0387` has been removed from the CI ignore list.

2026-11-30 已解决：将 `openidconnect` 从 `4.0.1` 升级到 `4.1.0` 后，`p256`/`p384`
已更新至 `0.14.0`（`crypto-bigint 0.7.11`），`ed25519-dalek` 已更新至 `3.0.0`
（`curve25519-dalek 5.1.0`），同时修复了 `RUSTSEC-2026-0387` 与 `RUSTSEC-2026-0620`。
CI 已移除 `--ignore RUSTSEC-2026-0387`。

## Frontend build dependency status / 前端构建依赖状态

On 2026-12-22 the lockfile updated `probe-image-size` to `7.5.0` for Less
and `parse5` to `8.1.1` for jsdom. The npm audit reported no vulnerabilities.

2026-12-22 锁文件将 Less 使用的 `probe-image-size` 升至 `7.5.0`，
将 jsdom 使用的 `parse5` 升至 `8.1.1`。npm 审计未发现漏洞。

Reviewed on 2026-12-04: `npm audit --audit-level=low` reports 0 vulnerabilities
and all temporary frontend build-tool exceptions have been removed from
`web/scripts/audit-policy.mjs`:

- [GHSA-gcqx-w48m-w2h4](https://github.com/advisories/GHSA-gcqx-w48m-w2h4) (`deepmerge`) was withdrawn on 2026-11-16.
- [GHSA-fc5q-39xc-vjpf](https://github.com/advisories/GHSA-fc5q-39xc-vjpf) (`picomatch`) was withdrawn on 2026-11-18.
- [GHSA-g3hv-75wg-m249](https://github.com/advisories/GHSA-g3hv-75wg-m249) (`minimatch`) was narrowed to `>=7.0.0, <11.0.1`; modern consumers use `11.0.10` and legacy `3.1.5` is outside the affected range.

2026-12-04 复核：`npm audit --audit-level=low` 报告 0 个漏洞，已从
`web/scripts/audit-policy.mjs` 中移除全部临时前端构建依赖例外：

- `GHSA-gcqx-w48m-w2h4`（`deepmerge`）已于 2026-11-16 撤回。
- `GHSA-fc5q-39xc-vjpf`（`picomatch`）已于 2026-11-18 撤回。
- `GHSA-g3hv-75wg-m249`（`minimatch`）受影响范围收窄为 `>=7.0.0, <11.0.1`，现代调用链已使用 `11.0.10`，旧路径 `3.1.5` 不再受影响。

The frontend lockfile also resolves GHSA-cf2h-pxjq-68xw and GHSA-hqmv-qgp3-jx75
with `minimatch 11.0.10`, GHSA-6jpm-p5cq-9q44 with `terser 5.51.4`, and
GHSA-37g9-w4hg-h9qr with `ws 8.23.1`.

前端锁文件使用 `minimatch 11.0.10` 修复 GHSA-cf2h-pxjq-68xw 和
GHSA-hqmv-qgp3-jx75，使用 `terser 5.51.4` 修复 GHSA-6jpm-p5cq-9q44，
使用 `ws 8.23.1` 修复 GHSA-37g9-w4hg-h9qr。

## Bundled SQLite WAL fix / 内嵌 SQLite WAL 修复

On 2026-11-14, the bundled SQLite dependency was updated to `libsqlite3-sys`
0.39.1 (SQLite 3.54.1), fixing
[RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459.html).
This advisory is not excepted. SQLx is temporarily pinned to upstream commit
`10462fa4414c6c7f1ed1d39bb31678e3b726878c` (PR #4502), because published SQLx
0.9.0 excludes the patched driver. Replace the Git pin with a stable release
once it permits `libsqlite3-sys` 0.39 or newer. Builds require Rust 1.94 or newer
and must retain locked dependency resolution. This changes no database schema;
back up the database using the existing backup command before upgrading.

2026-11-14：内嵌 SQLite 已升级到 `libsqlite3-sys` 0.39.1（SQLite 3.54.1），
修复 RUSTSEC-2026-0459，未为该告警添加例外。由于已发布的 SQLx 0.9.0
不允许使用修复版驱动，暂时固定到上游 PR #4502 的完整提交
`10462fa4414c6c7f1ed1d39bb31678e3b726878c`。稳定版支持 0.39 或更新的驱动后，
应将 Git 固定提交替换为稳定版。构建需要 Rust 1.94 或更新版本，并继续使用锁定依赖。
此更新不改变数据库结构；升级前请使用现有备份命令备份数据库。

## Reporting a vulnerability / 报告安全漏洞

Do not disclose suspected vulnerabilities in a public issue, discussion, or
pull request. Use GitHub's
[private vulnerability reporting](https://github.com/inbjo/MirrorProxy/security/advisories/new)
to send the maintainers a confidential report. If that form is unavailable,
email `2345@mail.com` with the subject `MirrorProxy security report`.

请勿在公开 Issue、Discussion 或 Pull Request 中披露疑似漏洞。请优先通过 GitHub
[私密漏洞报告](https://github.com/inbjo/MirrorProxy/security/advisories/new)联系维护者；若该入口不可用，
请发送邮件至 `2345@mail.com`，主题注明 `MirrorProxy security report`。

Include the affected version and configuration, impact, reproduction steps or
proof of concept, and any suggested mitigation. Remove credentials, access
tokens, private keys, personal data, and production logs that are not necessary
to reproduce the issue.

报告应包含受影响版本与配置、影响范围、复现步骤或 PoC，以及可选的缓解建议。请删除与复现无关的
凭据、访问令牌、私钥、个人信息和生产日志。

We aim to acknowledge a report within 7 days. We will coordinate validation,
remediation, release timing, and public disclosure with the reporter. Please do
not publish details until a fix is available or a disclosure date has been
agreed.

我们会尽量在 7 天内确认收到报告，并与报告者协调验证、修复、发布和公开披露时间。在修复版本可用
或双方约定披露日期之前，请勿公开漏洞细节。

## Scope / 范围

Reports about authentication or authorization bypasses, credential or secret
exposure, unsafe proxy routing, cache isolation, request smuggling, remote code
execution, and release or update integrity are especially useful. General bugs,
feature requests, and support questions belong in
[GitHub Issues](https://github.com/inbjo/MirrorProxy/issues).

我们尤其关注身份认证或授权绕过、凭据或秘密泄露、不安全的代理路由、缓存隔离、请求走私、远程代码
执行，以及发布或更新完整性问题。普通缺陷、功能建议和使用问题请提交到
[GitHub Issues](https://github.com/inbjo/MirrorProxy/issues)。
