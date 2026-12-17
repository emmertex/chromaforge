# 繁體中文（台灣）介面

> `CHROMAFORGE`, `chromaforge-cli`, `chromaforge`: [`brand.toml`](../brand.toml).

- 切換：「編輯 → 語言 → 繁體中文（台灣）」或「設定 → 一般 → 語言」（macOS：`應用程式選單 → 設定…` / `⌘,`），即時生效並寫入 `ui.json`；可於英文、`zh-hans`、`zh-hant`、日文間切換。
- 涵蓋：macOS 原生選單、程式內選單／子選單、快速鍵說明、照片編輯、裁切、遮色片、匯入／匯出、設定、41 個內建預設集與分類、內建描述檔、曲線／匯出預設集、歷史紀錄／版本面板、內建來源標題、日期群組／拍攝時間、照片庫開啟錯誤、主要進度。
- 不變項目：操作指令 ID、照片檔名、使用者命名相簿／預設集／中繼資料。未翻譯：技術錯誤、發行說明、部分新增文案。

## 建置與字型

- 建置指令：`CRAFT_FONTS_DIR=../craft-fonts cargo run --release -p lcc-app`（字型來源：[craft-fonts](https://github.com/storytold/craft-fonts)，本儲存庫不新增字型檔；未指定則缺 CJK 字形）。
- 桌面版優先以 Noto Sans CJK SC 顯示繁中（簡中規範字形），其次為日文字型；Web 版在 WASM 內嵌 BIZ UDPGothic Regular 並另載 Noto Sans CJK SC。

## 自動化與維護

- 畫面繪製：`CHROMAFORGE_LANGUAGE=zh-hant chromaforge-cli snapshot --demo -o zh-hant.png`
- 接受代碼：`zh-hant`、`zh-Hant`、`zh-TW`、`zh_TW.UTF-8`、`zh-HK`（統一儲存為 `zh-hant`）。
- 控制通道切換：
  ```json
  {"method":"ui.set","params":{"language":"zh-hant"}}
  {"method":"ui.menu.invoke","params":{"command":"app.language.traditionalChinese"}}
  ```
- 文案檔：`crates/ui-egui/locales/zh-hant.json`（靜態）與 `zh-hant-formats.json`（動態 `format!`，建置期檢查；所有 `*-formats.json` 須維持相同英文鍵）。
- 佔位符：保留 `{app}`（`display_name`）、`{cli}`、`{env}`（如 `About {app}` → `關於 {app}`）；用 `{:.0}` 消耗英文複數字尾引數。詳見 [`localization.md`](localization.md)。
- 測試：`CRAFT_FONTS_DIR=../craft-fonts cargo test -p lcc-ui-egui i18n::tests`（驗證目錄、指令／選單文字、語言切換、設定保存、資料名稱不變及桌面字形）。
