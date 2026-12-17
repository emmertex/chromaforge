# 日本語表示

> `CHROMAFORGE`, `chromaforge-cli`, `chromaforge`: [`brand.toml`](../brand.toml).

- **切替:** **編集 → 言語** または **設定 → 一般 → 言語**（`ui.json` の `language` に保存）。
- **対象:** メニュー、写真編集、マスク、切り抜き、設定、読み込み、書き出し、処理状況。未翻訳の技術エラー・補足情報・リリースノートは英語表示。コマンドID・ファイル名・ユーザー入力メタデータは不変。
- **フォント:** SIL OFL BIZ UDPGothic（通常・太字）を [storytold/craft-fonts](https://github.com/storytold/craft-fonts) から `CRAFT_FONTS_DIR=../craft-fonts` 指定時に組み込み（公式リリース含む。未指定時は動作するが日本語非表示）。
- **関連:** 中国語 [`localization-zh-hans.md`](localization-zh-hans.md) / 言語追加 [`localization.md`](localization.md)。

## 翻訳の保守・検証

- **カタログ:** `crates/ui-egui/locales/ja.json`（静的）、`ja-formats.json`（可変値、ビルド時に Rust `format!` 検証）。
- **プレースホルダー:** `{app}`・`{cli}`・`{env}`（`brand.toml`）は訳さず維持（例: `About {app}` → `{app}について`）。引数は `{n}` / `{0}`・書式指定（`{:.1}` 等）を維持し、英語単複数語尾は `{:.0}` で空化。
- **文脈付きキー:** スマートアルバムの真偽値は `"smart album value|Yes"` / `"No"`（あり／なし）、通常 UI は `"Yes"` / `"No"`（はい／いいえ）。詳細は [`localization.md`](localization.md)。

```sh
cargo test -p lcc-ui-egui i18n::tests # グリフ検証は CRAFT_FONTS_DIR 指定時のみ
CHROMAFORGE_LANGUAGE=ja chromaforge-cli snapshot ...
```
