# ufile-rust

UCloud 对象存储 UFile（US3）的**原生** Rust SDK。直接实现 UFile 的 REST 协议与
HMAC-SHA1 签名体系，不依赖 S3 兼容层。

[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

## 特性

- 异步 API（`tokio` + `reqwest` + rustls），客户端可 `Clone + Send + Sync`
- 对象操作：PUT / 表单上传 / 流式上传 / GET / 范围下载 / HEAD / DELETE / 复制 / 重命名
- 上传选项：存储类型、自定义元数据（`X-Ufile-Meta-*`）
- 上传回调 policy（简单上传与分片完成）
- 列表：前缀列表（`?list`）与目录式列表（`?listobjects`）
- 分片上传：初始化、上传分片、分片复制、完成、取消、分片列表，支持有界并发
- 对象标签、ACL、解冻、存储类型转换
- 私有对象预签名 URL
- Bucket 管理：创建、删除、更新、查询（UCloud OpenAPI）
- UFile 专属 ETag 计算与比较
- 统一错误类型，保留 HTTP 状态、服务端错误体和 `X-SessionId`

## 安装

```toml
[dependencies]
ufile = { git = "https://github.com/chennqqi/ufile-rust" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

## 快速开始

```rust
use ufile::{Config, UfileClient};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = UfileClient::new(Config::new(
        std::env::var("UFILE_PUBLIC_KEY")?,
        std::env::var("UFILE_PRIVATE_KEY")?,
        "cn-bj",
    ))?;

    let object = client.object("my-bucket");
    object
        .put_bytes("hello.txt", "hello world", Some("text/plain"))
        .await?;

    let body = object.get_bytes("hello.txt").await?;
    println!("{}", String::from_utf8_lossy(&body));

    object.delete("hello.txt").await?;
    Ok(())
}
```

## 配置

```rust
use std::time::Duration;
use ufile::{Config, Scheme, UfileClient};

let config = Config::new(public_key, private_key, "cn-bj")
    .with_proxy_suffix("ufileos.com")   // 对象域名后缀
    .with_scheme(Scheme::Https)         // 默认 HTTPS
    .with_endpoint("https://cdn.example.com") // 自定义域名，可选
    .with_timeout(Duration::from_secs(60))
    .with_verify_md5(true);             // 上传时发送 Content-MD5（默认 false）

let client = UfileClient::new(config)?;
```

- **Bucket 管理**必须使用账号 API 公私钥；对象操作可以使用账号密钥或 Bucket 级 Token。
- **STS 临时凭证**：使用临时 AK/SK，并通过 `Config::with_security_token` 传入
  `SecurityToken`。
- `region` 可在 `client.object("bucket").with_region("cn-gd")` 中按 Bucket 覆盖。

## 对象操作

```rust
let object = client.object("my-bucket");

// 文件 / 字节 / 流
object.put_file("dir/a.zip", "local.zip", Some("application/zip")).await?;
object.put_bytes("dir/data.bin", vec![1, 2, 3], None).await?;
let file = tokio::fs::File::open("local.bin").await?;
let length = file.metadata().await?.len();
object.put_reader("dir/stream.bin", file, length, None).await?;

// 表单上传（UCloud 建议 < 100 MB）
object.post_form_file("dir/small.txt", "small.txt", Some("text/plain")).await?;

// 上传回调
let result = object
    .put_bytes_with_policy(
        "dir/callback.txt",
        "payload",
        Some("text/plain"),
        r#"{"callbackUrl":"http://example.com/callback"}"#,
    )
    .await?;
println!("callback result: {:?}", result.callback_ret);

// 上传选项：存储类型与自定义元数据
use ufile::PutOptions;
let result = object
    .put_bytes_with_options(
        "dir/la.bin",
        "payload",
        &PutOptions::new()
            .storage_class(StorageClass::Ia)
            .metadata("env", "test"),
    )
    .await?;

// 下载
let bytes = object.get_bytes("dir/a.zip").await?;
object.download("dir/a.zip", "local-copy.zip").await?;
let response = object.get("dir/a.zip").await?;       // 流式响应
let stream = response.bytes_stream();
let first_kib = object.get_range("dir/a.zip", 0, Some(1023)).await?;

// 元信息 / 删除 / 复制 / 重命名
let head = object.head("dir/a.zip").await?;
object.delete("dir/a.zip").await?;
object.copy("dir/copy.zip", "my-bucket", "dir/a.zip").await?;
object.rename("dir/copy.zip", "dir/renamed.zip", false).await?;

// 列表
let list = object.list_prefix("dir/", "", 100).await?;
let listing = object.list_objects("dir/", "", "/", 100).await?;

// 标签 / ACL / 解冻 / 存储类型
use ufile::{StorageClass, Tag, TagSet};
object.put_tagging("dir/a.zip", &TagSet {
    tags: vec![Tag { key: "env".into(), value: "test".into() }],
}).await?;
object.put_acl("dir/a.zip", "public-read").await?;
object.restore("archive.bin").await?;
object.set_storage_class("dir/a.zip", StorageClass::Ia).await?;

// 预签名 URL
let url = object.presigned_get_url("dir/a.zip", Duration::from_secs(3600))?;
```

## 分片上传

```rust
// 一步式：读取本地文件，最多 10 个分片并发
let result = object
    .upload_file_multipart("big.bin", "big.bin", None, 10)
    .await?;

// 手动控制每个分片
use std::collections::BTreeMap;

let session = object.initiate_multipart("big.bin", Some("application/octet-stream")).await?;
// 也可以在初始化时指定存储类型与元数据：
// let session = object.initiate_multipart_with_options(
//     "big.bin",
//     &PutOptions::new().storage_class(StorageClass::Ia).metadata("env", "test"),
// ).await?;
let mut etags = BTreeMap::new();
for (number, chunk) in chunks.enumerate() {
    etags.insert(number, session.upload_part(number, chunk).await?);
}
let result = session.complete(&etags, None).await?;
// 任一步失败时可调用 session.abort().await
```

- 分片大小使用初始化响应中的 `BlkSize`（通常 4 MiB）。
- `partNumber` 从 **0** 开始；完成时按分片号升序、逗号拼接 ETag 作为请求体。
- 空文件请使用普通 `put_file` / `put_bytes`，分片上传要求至少一个分片。

## Bucket 管理

```rust
use ufile::BucketType;

let response = client
    .create_bucket("my-new-bucket", "cn-bj", BucketType::Private, None)
    .await?;
let buckets = client.describe_bucket(None, 0, 100, None).await?;
client.update_bucket("my-new-bucket", BucketType::Public, None).await?;
client.delete_bucket("my-new-bucket", None).await?;
```

## ETag

UFile 的 ETag 不是 S3 的 MD5 语义，而是按 4 MiB 分块计算：

```rust
let etag = ufile::etag_bytes(b"hello world");
let same = object.compare_etag("hello.txt", "local.txt").await?;
```

## 错误处理

```rust
match object.get_bytes("missing").await {
    Err(ufile::UfileError::Server { status, message, session_id, .. }) => {
        eprintln!("HTTP {status}: {message} (session {session_id:?})");
    }
    other => other?,
}
```

`UfileError::is_not_found()` 可用于判断 404；服务端错误保留原始响应体，便于排查签名与协议问题。

## 测试

```bash
cargo test                     # 单元测试 + wiremock HTTP 测试（签名、ETag、URL、请求构造）
cargo clippy --all-targets --all-features -- -D warnings
```

真实环境联调测试默认标记为 `#[ignore]`：

```bash
UFILE_PUBLIC_KEY=... UFILE_PRIVATE_KEY=... UFILE_REGION=cn-bj UFILE_BUCKET=... \
    cargo test --test live -- --ignored --nocapture
```

可用环境变量：`UFILE_PROXY_SUFFIX`、`UFILE_CUSTOM_ENDPOINT`、`UFILE_SECURITY_TOKEN`。

## 实现说明

- 签名以官方 Java 2.x SDK 为参考；`Date` 头采用 Go SDK 的做法留空（服务端接受，
  避免时区/时钟偏差）。如需自定义 Date，可直接使用公开的 `ufile::Signer`。
- 下载（`get` / `get_bytes` / `download`）内部使用预签名 URL，与 Go/Java SDK 的
  私有下载流程一致；匿名配置则直接访问公开 URL。
- 复制：简单复制不把 `x-ufile-copy-source` 纳入签名（与 Go/Java 的 `CopyObjectApi` 一致）；
  分片复制按 Java 2.x 的做法把 `x-ufile-copy-source[-range]` 纳入签名。
- 流式上传不会把整个文件读入内存；分片并发通过信号量限制在途分片数。

## 许可证

Apache-2.0，见 [LICENSE](LICENSE)。
