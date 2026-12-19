# Interfaz en español

> `CHROMAFORGE`, `chromaforge-cli`, `chromaforge`: [`brand.toml`](../brand.toml).

- **Activación:** **Editar → Idioma → Español** o **Ajustes → General → Idioma** (`language: "es"` en `ui.json`). `CHROMAFORGE_LANGUAGE` acepta `es`, `es-ES`, `es_MX.UTF-8`, `es-419`, etc.
- **Cobertura:** menús, atajos, biblioteca, revelado, recorte, máscaras, importación/exportación, ajustes, preestablecidos/perfiles integrados, historial, fechas, progreso. Errores técnicos inferiores y cadenas faltantes quedan en inglés.
- **Sin traducir:** nombres de archivo, IDs de comando, plantillas, álbumes/ajustes/metadatos propios.
- **Fuente:** Inter (sin fuentes adicionales).

## Terminología y estilo

- Instrucciones en infinitivo o forma impersonal («Hacer clic…», «Elegir…»), sin usted.

| Inglés | Español |
|---|---|
| Highlights / Shadows | Iluminaciones / Sombras |
| Dehaze | Eliminar neblina |
| Vibrance | Intensidad |
| Tint | Matiz |
| Hue (HSL) | Tono |
| Color Grading | Gradación de color |
| Preset | Ajuste preestablecido |
| Pick / Reject | Seleccionada / Rechazada |
| Upright | Vertical |
| Lens Corrections | Correcciones de lente |
| `{app}` (`brand.toml`) | `{app}` (sin traducir: `About {app}` → `Acerca de {app}`) |
| `{cli}`, `{env}` | sin cambios |

## Mantenimiento y comprobación

- **Catálogos:** `crates/ui-egui/locales/es.json`, `es-formats.json`. Claves en inglés fijas; Rust valida marcadores al compilar; plurales ingleses ocultos con `{:.0}`.

```sh
cargo test -p lcc-ui-egui i18n::tests -- --nocapture
CHROMAFORGE_LANGUAGE=es chromaforge-cli snapshot --demo -o espanol.png --size 1600x1000
```
