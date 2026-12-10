# Interface em português do Brasil

> `CHROMAFORGE`, `chromaforge-cli`, `chromaforge`: [`brand.toml`](../brand.toml).

- **Ativação:** **Editar → Idioma** ou **Configurações → Geral → Idioma** (`language` em `ui.json`).
- **Cobertura:** menus, edição de fotos, máscaras, recorte, configurações, importação, exportação e progresso. Erros técnicos, info complementar e notas de versão ficam em inglês; IDs de comando, nomes de arquivo e metadados do usuário não mudam.
- **Fontes:** Inter (regular/semibold) para texto geral; nomes de idiomas CJK (ex. `日本語`) usam [storytold/craft-fonts](https://github.com/storytold/craft-fonts).
- **Relacionados:** [`localization-zh-hans.md`](localization-zh-hans.md), [`localization-ja.md`](localization-ja.md), [`localization.md`](localization.md).

## Manutenção e testes

- **Catálogos:** `crates/ui-egui/locales/pt-br.json` (fixos), `pt-br-formats.json` (formatos, validados por `format!` do Rust no build). Chaves em inglês fixas.
- **Placeholders:** `{app}`, `{cli}`, `{env}` (`brand.toml`) não são traduzidos (`About {app}` → `Sobre o {app}`). Manter `{n}` / `{0}` e especificadores (`{:.1}`, `{d:+}`, `{:.0}%`); ocultar plural inglês (`"s"` / `""`) com `{:.0}`.

```sh
cargo test -p lcc-ui-egui i18n::tests # checagem de glifos só roda com CRAFT_FONTS_DIR
CHROMAFORGE_LANGUAGE=pt-br chromaforge-cli snapshot --demo --script tour.jsonl -o out.png --size 1600x1000
```
