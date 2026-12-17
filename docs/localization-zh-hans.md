# 简体中文界面

> `CHROMAFORGE`, `chromaforge-cli`, `chromaforge`: [`brand.toml`](../brand.toml).

- 支持英语、`zh-hans`、繁体中文（台湾）和日语，保存在 `ui.json` 的 `language` 字段。
- 切换入口：「编辑 → 语言」或「设置 → 一般 → 语言」（持久保存）。
- 翻译范围与 `zh-hant.json` 键集完全一致（1246 条，键与顺序一一对应）。
- **字体**：常规与半粗体使用 SIL OFL 的 **Noto Sans CJK SC**（简中）与 **BIZ UDPGothic**（日语），来自 [storytold/craft-fonts](https://github.com/storytold/craft-fonts)；设 `CRAFT_FONTS_DIR=../craft-fonts`（所有发布版）时内嵌，未设时触发 `cargo::warning` 且 CJK 字符显示为方框。
- 仅作用于显示层（命令 ID、文件名、用户输入元数据不变）；未翻译的技术错误、补充说明、发行说明仍为英文。
- **网页版**：`app_zh_hans.otf`（Noto Sans CJK SC）在启动时独立加载，避免 ~16 MB 字体打入 WASM；部署需上传整个 `target/web-site/`。
- 日期分组标题与拍摄时间使用中文格式（如 `2026年9月20日 星期日`）。

## 翻译维护

- 目录：`crates/ui-egui/locales/zh-hans.json`（静态）与 `zh-hans-formats.json`（含参数格式串），均以英文原文为键。
- 格式约定（构建时由 Rust `format!` 校验，错写即编译失败）：
  - 具名占位符：`{n}`、`{label}`、`{total}` 等保持英文键中的名字。
  - 位置占位符：`{0}`、`{1}`… 按无名参数顺序（0 起）调整语序，如 `Added {n} photo{} to “{}”` → `已将 {n} 张照片添加到“{1}”{0:.0}`。
  - 保留格式说明符（`{:.1}`、`{d:+}`、`{:.0}%`）；用 `{:.0}` 消耗不输出的英文单复数后缀参数。
  - 品牌占位符原样保留：`{app}`（`display_name`）、`{cli}`（命令行名）、`{env}`（环境变量前缀），如 `About {app}` → `关于 {app}`。
- 渲染检查：`CHROMAFORGE_LANGUAGE=zh-hans chromaforge-cli snapshot ...`
- 测试：`cargo test -p lcc-ui-egui i18n::tests`（字形检查仅在设置 `CRAFT_FONTS_DIR` 时运行）；缺失译文回退英文，由 `i18n::tests::translation_gaps_report` 列出（不导致失败）。
