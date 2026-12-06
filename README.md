# OpenClaw (Rust)

Asistente personal que ejecuta tareas reales en tu equipo. Un solo binario, sin Node ni servicios externos.

```bash
cargo build --release
./target/release/openclaw config init      # crea ~/.openclaw (700), config y .env (600)
./target/release/openclaw doctor           # revisa la instalación
./target/release/openclaw agent -m "lista los archivos del workspace"
./target/release/openclaw gateway run      # ws://127.0.0.1:18789
```

Procedimiento completo, arquitectura y reversa: [MANUAL.md](MANUAL.md). Errores y reglas aprendidas: [LECCIONES.md](LECCIONES.md).
