# Lecciones

## 1. Un proxy de salida intercepta también a proveedores locales
- **Error:** una llamada a un modelo en `127.0.0.1` puede ir al proxy HTTP del sistema y fallar.
- **Causa raíz:** reqwest usa `HTTPS_PROXY`/`HTTP_PROXY` del entorno (feature `system-proxy`).
- **Regla:** en equipos con proxy, definir `NO_PROXY=127.0.0.1,localhost` para proveedores locales.

## 2. Limpiar el repositorio sin perder trabajo no versionado
- **Error:** `git clean -fdx` borra sin retorno archivos no rastreados.
- **Causa raíz:** mezclar la limpieza de lo versionado con lo no versionado.
- **Regla:** retirar código con `git rm` (recuperable desde el historial) y revisar antes
  `git status --ignored`; nunca `git clean -x` sobre trabajo propio.

## 3. Variables de entorno en Rust 2024
- **Error:** `std::env::set_var` es `unsafe` en edición 2024.
- **Causa raíz:** modificar el entorno con hilos activos es una carrera de datos.
- **Regla:** cargar `.env` en `main` antes de crear el runtime de tokio.
