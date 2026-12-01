# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## 项目概况

- 目标：为 UCloud 对象存储 UFile（现称 US3）实现**原生** Rust SDK，直接封装 UFile 的 REST API 与 HMAC-SHA1 签名体系。
- 明确不做：S3 兼容层。市面上 S3 SDK 已足够多，本项目的价值在于完整、正确地覆盖 UFile 原生协议。
- 当前状态：已实现可编译、可测试的 async-first SDK（`Cargo.toml`、`src/`、`examples/`、`tests/`）。单元测试与 wiremock HTTP 测试覆盖签名、ETag、URL 编码、请求构造；真实环境联调测试默认 `#[ignore]`。
- 本地工具链：`cargo` / `rustc` 1.99.1，`stable-x86_64-pc-windows-msvc`。
- 官方参考实现（按参考优先级）：
  - Go SDK：<https://github.com/ufilesdk-dev/ufile-gosdk> —— 代码扁平、单文件职责清晰，适合对照协议细节。
  - Java 2.x SDK：<https://github.com/ucloud/ufile-sdk-java> —— 多模块、Builder API、同步/异步、进度回调，适合参考 API 形态与工程结构。
  - Java 1.x（`ufilesdk-dev/ufile-sdk-java`）已废弃，仅作历史参考。
  - UFile 文档：<https://docs.ucloud.cn/ufile/README>；地域列表：<https://docs.ucloud.cn/api/summary/regionlist>。

两份参考实现的行为存在少量差异（尤其是签名用的 `Date` 头、复制请求的签名字段），遇到分歧时以实现 Java 2.x 的行为为准，并用真实环境验证。

## 常用命令

```bash
cargo build                              # 构建
cargo test                               # 全部单元测试
cargo test --test mock                   # HTTP mock 测试（无需凭据）
cargo test auth::                        # 按模块过滤
cargo test signature_matches_reference   # 运行单个测试
cargo fmt --all                          # 格式化
cargo fmt --all -- --check               # 仅检查
cargo clippy --all-targets --all-features -- -D warnings
cargo doc --no-deps --open
cargo run --example put_object           # 示例（需凭据）
cargo run --example multipart_upload
cargo run --example list_buckets
```

联调测试依赖真实 UFile 凭据，默认 `#[ignore]`，按需开启：

```bash
cargo test --test live -- --ignored --nocapture
```

所需环境变量见下文「测试策略」。

## 参考实现的取舍

**Go SDK**（`auth.go`、`request.go`、`file.go`、`file_mutipart_upload.go`、`io.go`、`bucket.go`）：

- 优点：一个 `UFileRequest` 承载 auth、bucket、host、http client，并保留 `LastResponseStatus/Header/Body` 便于排错；分片上传的并发模型直观。
- 缺点：request 实例有可变状态、非线程安全；每个并发操作必须新建实例；错误只返回字符串，不区分客户端/服务端错误。
- Rust 版**不要**照搬可变 request 实例：client 应可 `Clone + Send + Sync`，请求上下文保持局部。

**Java 2.x SDK**（`ufile-core` + `ufile-client-java`）：

- 推荐作为 API 形态参考：`UfileClient` 持有全局 HTTP client；按操作提供 Builder API（`PutFileApi`、`InitMultiUploadApi` 等）；同步 `execute()` + 异步 `executeAsync(callback)`；本地签名器 / 远程签名服务器 / STS 临时凭证；上传下载进度回调；细分的异常层次。
- HTTP 使用 OkHttp；Rust 版推荐 `reqwest` + `tokio`。

## 原生 UFile 协议要点

实现时以下规则不可臆测，必须与参考实现和真实服务对齐。

### 凭据与地域

- 两种凭据：UCloud API 公私钥用于 **Bucket 管理**；Bucket 级 Token（同样是一对公私钥）可用于**文件管理**。
- STS 临时授权：使用临时 AK/SK，并额外发送 `SecurityToken` 请求头。
- 地域形如 `cn-bj`、`cn-gd`；对象域名后缀默认 `ufileos.com`（可配置）。

### 端点

对象操作（文件管理）：

```
{scheme}://{bucket}.{region}.{proxy_suffix}/{key}
```

- Java 2.x 默认 `https`，Go SDK 默认 `http`；Rust 版默认 `https` 并允许配置。
- 使用自定义域名时，域名整体替换 `{bucket}.{region}.{proxy_suffix}` 部分。
- `key` 需做 URL 路径编码：保留 `/` 作为分隔符，空格、中文等必须转义。

Bucket 管理（UCloud OpenAPI，非对象域名）：

```
GET https://api.ucloud.cn?Action=CreateBucket|DeleteBucket|UpdateBucket|DescribeBucket&...
```

### 签名

**对象请求（Header 鉴权）**：

```
StringToSign = METHOD \n
               Content-MD5 \n
               Content-Type \n
               Date \n
               [x-ufile-copy-source:<value>\n]        # 仅复制请求；Java 2.x 纳入签名
               [x-ufile-copy-source-range:<value>\n]  # 仅分片复制
               /<bucket>/<key>
               [<policy>]                              # 上传回调时追加

Authorization: UCloud <public_key>:<Base64(HMAC-SHA1(private_key, StringToSign))>[:<policy>]
```

- 空值字段保留，不能省略换行。
- Go SDK 的 `Authorization` 不纳入复制相关头；Java 2.x 的简单复制（`CopyObjectApi`）同样不纳入，但分片复制（`UploadCopyPartApi`）会把 `x-ufile-copy-source[-range]` 纳入签名。本实现按此区分：`copy` 不纳入，`upload_part_copy` 纳入。
- `Date` 头：Java 2.x 使用 `yyyyMMddHHmmss`（`SimpleDateFormat` 默认时区）；Go SDK 不设置 `Date`，签名中的 Date 为空串。两者服务端都接受，但**发送的头必须与签名字符串一致**。本实现沿用 Go 的做法（留空），`Signer` 仍允许显式传入 Date。

**私有下载 / 预签名 URL**：

```
StringToSign = METHOD \n Content-MD5 \n Content-Type \n Expires \n /<bucket>/<key>
URL: {object_url}?UCloudPublicKey=..&Signature=..&Expires=..
```

`Expires` 为 Unix 秒级时间戳；签名值仍为 Base64(HMAC-SHA1)。

**Bucket 管理（Query 鉴权）**：

```
1. 汇总所有查询参数（含 Action、BucketName、Type、Region、ProjectId、PublicKey）
2. 按参数名排序，拼接 k+v（不含分隔符）
3. 末尾拼接 private_key
4. Signature = lowercase_hex(SHA1(...))
5. 将 Signature 作为最后一个查询参数
```

注意 `PublicKey` 参与签名；签名是对排序后的参数串做 SHA1，不是 HMAC。

**上传回调 policy**：JSON 经 URL-safe Base64 编码；base64 串既追加到 StringToSign 末尾，也作为 `Authorization` 的第三个冒号字段。policy 长度上限 4096 字节。

### 主要操作路径

| 操作 | 方法与路径 |
| --- | --- |
| 简单上传 | `PUT /<key>`，文件内容作 body；`Content-Type`、可选 `Content-MD5` |
| 表单上传 | `POST /`，`multipart/form-data`，表单含 `Authorization`、`FileName`、`file` 等字段 |
| 下载 / 元信息 / 删除 | `GET /<key>`、`HEAD /<key>`、`DELETE /<key>` |
| 前缀列表 | `GET /?list&prefix=&marker=&limit=` |
| 目录式列表 | `GET /?listobjects&prefix=&marker=&delimiter=&max-keys=` |
| 初始化分片 | `POST /<key>?uploads`，响应含 `UploadId`、`BlkSize` |
| 上传分片 | `PUT /<key>?uploadId=..&partNumber=N`，`partNumber` 从 **0** 开始 |
| 完成分片 | `POST /<key>?uploadId=..[&newKey=..]`，body 为按序逗号拼接的 ETag 列表 |
| 取消分片 | `DELETE /<key>?uploadId=..` |
| 已上传分片列表 | `GET /?muploadpart&uploadId=..&max-parts=..&part-number-marker=..` |
| 复制 | `PUT /<dst_key>` + `X-Ufile-Copy-Source: /<src_bucket>/<src_key>` |
| 重命名 | `PUT /<key>?newFileName=<new>&force=<bool>` |
| 范围下载 | `GET /<key>` + `Range: bytes=start-[end]` |
| 分片复制 | 复制分片时再加 `X-Ufile-Copy-Source-Range: bytes=start-end` |
| 标签 / ACL | `?tagging`（PUT/GET/DELETE JSON）、`?acl` + `X-Ufile-Object-Acl` |
| 解冻 / 存储类型 | `PUT /<key>?restore`、`PUT /<key>?storageClass=STANDARD|IA|ARCHIVE` |

其他常用头：`X-Ufile-Storage-Class`、`X-Ufile-Meta-*`（自定义元数据，总量 ≤ 8KB）、`X-Ufile-Metadata-Directive`、`SecurityToken`。

### UFile ETag

与 S3 的 MD5 语义不同，比较本地/远端 ETag 时必须按 UFile 算法：

```
block_count = ceil(file_size / 4 MiB)
inner = SHA1(整个文件)                                  # block_count <= 1
      = SHA1(concat(SHA1(每个 4 MiB 块)))               # 多块
etag = base64url(LE32(block_count) || inner)            # 4 字节小端块数前缀
```

### 错误语义

- 非 2xx 即失败；`DELETE` 成功常见返回 `204`。
- 对象操作错误 body 为 JSON（如 `ErrMsg`），响应头 `X-SessionId` 用于排错；`HEAD`/`DELETE` 可能无 body。
- Bucket 管理接口返回 JSON，`RetCode == 0` 表示成功，否则 `Message` 为错误信息。
- SDK 应把 HTTP 状态、错误体、`X-SessionId` 一起带进错误类型，而非只返回字符串。

## 代码结构

```
src/
  lib.rs          # 公开导出
  auth.rs         # Signer：对象 Header 签名、预签名 URL、Bucket query 签名、policy 编码
  config.rs       # Config / Credentials / Scheme
  client.rs       # UfileClient：共享 reqwest::Client，object() 入口
  http.rs         # URL 构造、key 编码、响应检查、错误体解析辅助
  bucket.rs       # Bucket 管理 API 与响应模型
  object.rs       # ObjectClient：对象操作、列表、标签/ACL、ETag 比较、预签名
  multipart.rs    # MultipartUpload、分片上传/复制/完成/取消/列表、有界并发
  etag.rs         # UFile ETag 算法
examples/         # put_object / multipart_upload / list_buckets
tests/live.rs     # #[ignore] 真实环境联调测试
tests/mock.rs     # wiremock HTTP 层测试：URL、查询参数、签名头、响应解析
```

已确定的实现决策：

- async-only，`tokio` + `reqwest`（rustls），客户端 `Clone + Send + Sync`。
- 公开 API 使用具体方法（`put_bytes` / `put_file` / `upload_file_multipart` 等），不照搬 Go 的可变 request，也未引入 Java 式泛型 Builder；如后续需要可加独立 builder 层。
- `Date` 头留空，与 Go SDK 一致；签名原语仍允许调用方通过 `Signer` 自定义 Date/headers/policy。
- 复制/分片复制请求把 `x-ufile-copy-source[-range]` 纳入签名（对齐 Java 2.x）。
- 分片并发默认 10，可通过参数覆盖（上限 64），失败即 abort。
- `verify_md5` 默认 false；为 true 时上传会额外读一遍文件计算 MD5。

尚未实现（扩展时参考 Java 2.x）：

- 远程签名服务器（`UfileObjectRemoteAuthorization` 对应物）。
- PutPolicy 的类型化构造器（`put_*_with_policy` / `complete_with_policy` 接受原始 JSON 字符串）。
- 分片完成阶段的自定义元数据 / `X-Ufile-Metadata-Directive` 选项尚未封装（初始化与简单 PUT 已支持 metadata 和 storage class）。
- Append / 图片处理（iop）等 Java SDK 中的扩展操作。
- 同步（blocking）API 与进度回调。

## 测试策略

- **签名单测**：用固定公私钥与请求参数，对 HMAC-SHA1/Base64、bucket 参数排序拼接、presigned URL 生成做断言；测试向量可从 Go/Java SDK 手动算出后固化。
- **ETag 单测**：空文件、单块、恰好 4 MiB、多块带余数、`block_count` 小端编码。
- **URL 编码单测**：中文、空格、`+`、`%`、保留 `/` 的 key。
- **HTTP mock 测试**（`tests/mock.rs`，wiremock）：验证实际发出的路径、查询参数、`Authorization` 头、表单/分片请求体与响应解析，不需要凭据。
- **联调测试**：默认 `#[ignore]`，通过环境变量提供凭据，例如：
  - `UFILE_PUBLIC_KEY` / `UFILE_PRIVATE_KEY`
  - `UFILE_BUCKET` / `UFILE_REGION`
  - `UFILE_PROXY_SUFFIX`（默认 `ufileos.com`）
  - `UFILE_CUSTOM_ENDPOINT`、`UFILE_SECURITY_TOKEN`（可选）
- 示例与测试都不得硬编码真实凭据；提交前检查 diff。
- 报告测试结果时说明哪些用例因缺少凭据而未运行。

## 发布相关信息

- crate 名称：`ufile`（单 crate，无 workspace）
- MSRV：1.82；当前开发工具链 1.99.1
- 许可证：Apache-2.0
