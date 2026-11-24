# Rust 依赖许可证目录

Windows 安装包和 Linux 服务端归档均附带 `THIRD-PARTY-RUST.txt` 和 `THIRD-PARTY-RUST.zip`。文本目录按 crate 名称、版本标注适用平台、声明的许可、上游仓库和发布源码下载地址。ZIP 内的 `INDEX.json` 将每个组件对应到原始授权文件、署名和 NOTICE。可在 `texts/<SHA-256>.txt` 读取原文。多个组件使用相同字节时共用一个文件。

## 重新生成

在仓库根目录使用 Python 3.11 或以上版本，并将 Rust 工具链中的 Cargo 加入 PATH。首次运行可联网下载当前锁定版本的 crate 和补充授权文件。

```sh
python packaging/rust_licenses.py
python packaging/rust_licenses.py --offline --check
```

生成器对两个发布目标运行 `cargo metadata --locked --format-version 1 --filter-platform`，再用 Cargo 的默认发布功能和 `cargo tree --locked --edges normal,build` 确定每个程序的构建依赖。Windows 根包为 `desk-client`、`desk-media`、`desk-windows`；Linux 根包为 `desk-signal`。更改打包目标时同步更新生成器的 `TARGETS`。目录中的锁文件摘要按 LF 换行计算，以便不同 Git 检出环境重现。

生成器验证本地 Cargo 缓存中每个已发布 crate 的原始压缩包与 `Cargo.lock` 记录的 SHA-256 相符，并读取其中的许可证、版权、署名文件和选定的内嵌授权段落。部分包发布时省略了仓库根目录的授权文件。`rust-license-sources.json` 列出相应包版本、固定的上游源码版本、文件地址与内容摘要。升级这类依赖时重新核对发布压缩包中的 `.cargo_vcs_info.json` 和对应版本的 LICENSE。

`mac 0.1.1` 的 crate 包含作者和许可声明，`seahash 4.1.0` 的清单声明 MIT。两者发布包均缺少独立的完整授权文本；补充的 SPDX 标准参考文本在目录中单独标明。工作区自身的来源按相对目录列出，当前四个 Cargo 清单均未指定项目许可证。GStreamer 与 Microsoft 的二进制分发信息另见 `THIRD-PARTY.txt`。

离线校验需要本地 Cargo 发布包缓存。补充文件可从已生成的 ZIP 读取，也可由 `--cache <目录>` 提供，每个缓存文件按内容的 SHA-256 命名。使用 `--output <目录>` 可以生成到其他位置。
