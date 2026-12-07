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

## 4. Un `rust-version` declarado sin probar es falso
- **Error:** se declaró 1.85; las dependencias exigen 1.89.
- **Causa raíz:** el valor se escribió por la edición 2024, no por compilar con esa versión.
- **Regla:** fijar `rust-version` solo tras `cargo +<versión> test --locked`, y mantener el trabajo `msrv` en CI.

## 5. `ring` quedó obsoleto en rustls
- **Error:** clippy falló con `default_provider` obsoleto al cambiar a `ring` para simplificar la compilación estática.
- **Causa raíz:** rustls marca `ring` obsoleto por no tener intercambio de claves post-cuántico; el problema real era la falta de `musl-gcc`.
- **Regla:** mantener `aws-lc-rs` e instalar `musl-tools`; diagnosticar la herramienta que falta antes de cambiar dependencias.

## 6. Elegir la base del ISO según lo que la red permite
- **Error:** el mirror de Alpine y el de Debian devolvían 403 desde el proxy de salida del entorno de construcción.
- **Causa raíz:** el entorno solo permite el archivo de Ubuntu y registros de paquetes conocidos.
- **Regla:** probar el acceso a cada mirror antes de elegir la base; dejar la distribución como parámetro del build
  (`SUITE`, `MIRROR`) para cambiarla sin reescribir.

## 7. `env -i` en el chroot borra el proxy
- **Error potencial:** `apt-get` dentro del chroot no descargaría nada detrás de un proxy.
- **Causa raíz:** limpiar el entorno con `env -i` quita `http_proxy`/`https_proxy`.
- **Regla:** en el helper del chroot conservar solo las variables de proxy y nada más.

## 8. `mksquashfs` y `SOURCE_DATE_EPOCH`
- **Error:** `FATAL ERROR: SOURCE_DATE_EPOCH and command line options can't be used at the same time`.
- **Causa raíz:** con `SOURCE_DATE_EPOCH` exportada, mksquashfs ya fija las fechas y rechaza `-mkfs-time`/`-all-time`.
- **Regla:** para builds reproducibles exportar solo `SOURCE_DATE_EPOCH`; no duplicar la fecha con opciones.
  El kernel se copia con `install -m 0644` (en `/boot` viene en 0600) y el rootfs lleva `zstd` para que el
  initramfs no caiga a gzip.

## 9. Argumentos extra de `grub-mkrescue`
- **Error:** `xorriso : FAILURE : Not a known command: '-joliet-long'`.
- **Causa raíz:** grub-mkrescue pasa sus argumentos extra a `xorriso -as mkisofs`; tras un `--` xorriso
  vuelve a su modo nativo y ya no entiende opciones de mkisofs.
- **Regla:** poner `-V -r -J -joliet-long` sin `--` y verificar con
  `xorriso -indev <iso> -toc` (debe decir `ISO offers: Rock_Ridge Joliet`) y `-report_el_torito plain`.

## 10. Etiqueta FAT de la partición EFI
- **Error:** `mkfs.vfat: Label can be no longer than 11 characters` al instalar a disco (`OPENCLAW-ESP`).
- **Causa raíz:** las etiquetas de volumen FAT admiten como máximo 11 caracteres.
- **Regla:** usar `OPENCLAWESP`; probar el instalador de punta a punta en QEMU contra un disco virtual,
  no solo con `bash -n`.

## 11. Compilar el fork de Engram en un entorno con red restringida
- **Error:** `Could not resolve 'deb.debian.org'` dentro del `docker build` del fork.
- **Causa raíz:** el entorno de desarrollo solo deja salir a hosts permitidos; Debian no lo está.
- **Regla:** no rodear la restricción; la compilación del fork se verifica en el job `apps` del CI, que tiene
  internet normal. Lo no ejecutado en local se declara como tal.

## 12. Docker Hub limita descargas por IP
- **Error:** `429 Too Many Requests` al bajar las imágenes de Supabase en paralelo.
- **Causa raíz:** límite de descargas anónimas por IP compartida.
- **Regla:** reintentar con `COMPOSE_PARALLEL_LIMIT=1` y espera; en el equipo final, un `docker login` evita el límite.

## 13. Valores de ejemplo en plantillas de terceros
- **Riesgo:** el `.env.example` de Supabase trae claves de demostración (JWT, contraseñas) públicas.
- **Regla:** en el repo esas variables van vacías (`env.template`); `openclaw-apps` las genera al activar y
  aborta si alguna queda vacía. Nada de valores de ejemplo que puedan acabar en producción.

## 14. `bash -n` con varios archivos
- **Error:** `bash -n a b c` solo comprueba `a`; los demás pasan como argumentos.
- **Regla:** comprobar cada script en un bucle y sumar `shellcheck` (limpio incluso en nivel `info`).

## 15. Token del Gateway creado a la vez por dos procesos
- **Error (revisión):** el servicio y `openclaw-token` podían generar tokens distintos en el primer arranque;
  el último en escribir pisaba al otro y el token mostrado no autenticaba.
- **Causa raíz:** "leer, si no existe crear" sin exclusión.
- **Regla:** publicar archivos compartidos de forma atómica: escribir un temporal completo y enlazarlo con
  `hard_link` (falla si ya existe); quien pierde lee el del ganador. Cubierto por un test con 16 hilos.

## 16. Escrituras concurrentes y validaciones tardías en scripts de sistema
- **Errores (revisión):** dos `openclaw-setkey` a la vez perdían una clave; dos `openclaw-install` podían
  pisarse en el mismo disco; un nombre de administrador existente (`root`) hacía fallar `useradd` después de
  borrar el disco.
- **Regla:** `flock` en toda lectura-modificación-escritura y sobre el dispositivo antes de tocarlo; validar
  todo dato del usuario antes de la primera acción destructiva.

## 17. Bearer token en claro por la red
- **Riesgo (revisión):** el Gateway escuchaba en `0.0.0.0` sin TLS; cualquiera en la LAN podía leer el token.
- **Regla:** los servicios propios escuchan en loopback y salen a la red solo detrás de TLS (nginx, TLS 1.3,
  certificado por máquina fijado por huella). El test de arranque comprueba `/health` por HTTPS.

## 18. Avisos de clippy de una versión nueva
- **Error:** `collapsible_if` con Rust 1.97 en tres sitios: el CI (`-D warnings`) habría fallado.
- **Regla:** correr `cargo clippy --all-targets -- -D warnings` con la versión fijada del CI antes de cada push.

## 19. Un CI que nunca corrió no verifica nada
- **Hecho:** el repositorio no muestra ninguna ejecución de GitHub Actions en la rama del ISO.
- **Regla:** no dar por "verificado en CI" lo que no tiene una ejecución con resultado; decir qué se probó en
  local y qué queda pendiente de que Actions esté habilitado.

## 20. Directivas de nginx según la versión empaquetada
- **Error:** `unknown directive "http2"`: nginx no arrancó en el ISO y el Gateway quedó sin acceso por TLS.
- **Causa raíz:** `http2 on;` existe desde nginx 1.25.1; Ubuntu 24.04 trae 1.24.
- **Regla:** escribir la configuración para la versión del paquete y validarla en el build con `nginx -t`
  dentro del chroot (con un certificado desechable que se borra antes de empaquetar). Sin `listen [::]`: con
  IPv6 deshabilitado nginx no arranca.

## 21. `flock` sobre un disco y `udevadm settle`
- **Error:** tras añadir el bloqueo exclusivo del disco, el instalador abortó con "Timed out for waiting the udev
  queue being empty". La prueba de instalación lo detectó antes de publicar.
- **Causa raíz:** udev no procesa un disco bloqueado por otro proceso (convención de systemd), así que
  `udevadm settle` esperaba un trabajo que no podía avanzar mientras el instalador tuviera el bloqueo.
- **Regla:** con el disco bloqueado, esperar a los nodos de partición que crea el kernel y leer metadatos con
  `blkid -p` (sondeo directo); udev se pone al día al liberar el bloqueo. Toda corrección se vuelve a probar
  de punta a punta.

## 22. Secretos vacíos tras un corte de luz
- **Error:** el disco instalado arrancó bien la primera vez; en el segundo arranque nginx falló con "cannot load
  certificate": `cert.pem` y `key.pem` existían con 0 bytes. La VM se apagó de golpe y ext4 solo había
  guardado los nombres.
- **Causa raíz:** archivos escritos sin `fsync` y un servicio que decidía "ya existe, no regenerar" mirando solo
  la existencia del archivo.
- **Regla:** todo secreto se escribe en temporal, `fsync`, se renombra y se sincroniza el directorio; al
  arrancar se valida el contenido (el certificado corresponde a la clave), no la existencia. El token del
  Gateway hace `sync_all` antes de publicarse. La prueba arranca el disco dos veces.

## 23. Apps en HTTP plano y un origen sin puerto
- **Error:** las apps opcionales publicaban HTTP plano en todas las interfaces: contraseñas, claves de API y
  datos viajaban sin cifrar por la red, y Postgres de Supabase también. Invoice Ninja confiaba en cualquier
  `X-Forwarded-*` (`TRUSTED_PROXIES=*`) con el puerto expuesto, así que cualquiera en la red podía falsearlas.
  Engram armaba sus orígenes permitidos (CORS y WebSocket) con `PHX_HOST` sin puerto, y el navegador envía
  `https://IP:4000`: el origen nunca coincidía.
- **Causa raíz:** cada app se publicó como venía en su compose, sin un frente común. "Funciona en la LAN" se tomó
  como suficiente, y el formato de `PHX_HOST` no se comprobó leyendo el código del fork.
- **Regla:** todo servicio del sistema publica solo en 127.0.0.1 y sale a la red por nginx con TLS (mismos
  snippets que el Gateway). Las cabeceras de proxy las fija nginx. Los protocolos que no son HTTP llevan TLS
  propio y obligatorio (Supavisor `enforce_ssl`). La prueba verifica el certificado, la publicación solo en
  loopback, la redirección de `http://` y el rechazo sin TLS. Si una app lee una variable de entorno, se mira en
  su código cómo la usa.

## 24. Apps "del sistema" que el agente no podía usar
- **Error:** las apps se instalaban en el sistema, pero OpenClaw no tenía forma de activarlas ni de usar sus APIs:
  el servicio corre como `openclaw` con `NoNewPrivileges` (sudo nunca funcionaría) y las credenciales estaban en
  `.env` de root.
- **Causa raíz:** se diseñó la capa de apps para un administrador humano y no se definió el consumidor real.
- **Regla:** cada capacidad del sistema se expone al agente con privilegio mínimo y verificable: un broker root por
  socket con un conjunto cerrado de órdenes (nada destructivo, nada que muestre secretos), una credencial propia por
  app en un archivo root:grupo 0640, y herramientas que solo llegan a loopback, a prefijos de la API y con cabeceras
  permitidas. Se prueba con el binario real contra la app real (fila escrita y leída, factura creada), no solo con
  tests unitarios. Al comprobar una respuesta JSON no se asume su formato (Invoice Ninja la devuelve indentada).

## 25. Root escribiendo en un directorio de otro usuario
- **Error:** `openclaw-setkey` (root) creaba un temporal, hacía `chown` y leía `.env` dentro de
  `/var/lib/openclaw`, que es del usuario `openclaw`; la reparación del doctor hacía `chown`/`chmod` del mismo
  `.env`. Un enlace simbólico o un cambio del temporal en ese directorio redirigía la escritura o el `chown` de
  root a un archivo del sistema (`/etc/shadow`).
- **Causa raíz:** se razonó sobre el archivo y no sobre quién controla el directorio que lo contiene.
- **Regla:** root no crea, lee ni cambia permisos en directorios de otro usuario: la operación corre como ese
  usuario (`runuser -u`), y se rechazan enlaces y archivos que no sean normales. Se prueba con el ataque real
  (enlace a `/etc/shadow`).

## 26. `die` dentro de una función con `||`
- **Error:** `grant "$app" || echo aviso` nunca mostraba el aviso: `die` hace `exit` y cerraba todo
  `openclaw-apps enable` aunque la app ya corriera.
- **Causa raíz:** `exit` en una función termina el script; `||` no lo captura.
- **Regla:** una función que puede llamar `die` y cuyo fallo es tolerable se ejecuta en subshell:
  `(grant "$app") || …`.

## 27. Revocar y que el agente se lo devuelva solo
- **Error:** `openclaw-apps revoke` quitaba el acceso, pero `enable` (que el agente puede pedir por el broker)
  lo volvía a conceder.
- **Causa raíz:** la revocación no dejaba estado; `enable` no distinguía "nunca concedido" de "quitado por el
  administrador".
- **Regla:** una decisión del administrador persiste como estado de root (marca) que las órdenes del agente
  respetan; solo el administrador la deshace.

## 28. Una app reclamable antes de tener dueño
- **Error:** Engram abría su puerto TLS y después se reclamaba la cuenta de administrador: en ese intervalo
  cualquiera en la red podía registrarse primero. Supabase dejaba el registro público abierto y autoconfirmado.
- **Causa raíz:** el orden "arrancar, publicar, configurar" copiado de la instalación manual.
- **Regla:** primero se asegura la app en loopback (dueño, registro cerrado) y solo después se publica.

## 29. Ejecutar órdenes del modelo con el entorno y los permisos del servicio
- **Error:** `exec` heredaba el entorno del Gateway (claves de API) y podía leer el token, `.env` y la base de
  datos; un proceso en segundo plano sobrevivía al tiempo límite y la salida no tenía tope.
- **Causa raíz:** se confinó a nivel de herramientas de archivos y no a nivel de proceso.
- **Regla:** todo comando del modelo corre con entorno vacío salvo una lista, Landlock limitado al workspace,
  grupo de procesos propio (se mata el grupo) y salida acotada; y cambiar el sistema exige aprobación del usuario
  en la ventana de chat. Se prueba con el binario real que el token queda fuera de alcance.

## 30. Un buscador que arranca "sano" pero no escucha
- **Error:** SearXNG quedaba "Healthy" y no respondía: el servidor intentaba escuchar en `::` y el host no tenía
  IPv6 en Docker.
- **Causa raíz:** la imagen no trae healthcheck y su escucha por defecto asume IPv6.
- **Regla:** fijar la dirección de escucha (`GRANIAN_HOST=0.0.0.0`) y verificar la app con una petición real a su
  API, no con el estado del contenedor.

## 31. Anti-SSRF que se rompe detrás de un proxy
- **Error:** `web_fetch` resolvía DNS antes de conectar y fallaba en redes que solo salen por proxy.
- **Causa raíz:** se asumió DNS directo siempre.
- **Regla:** con conexión directa, resolver, comprobar y fijar las direcciones; con proxy del entorno, rechazar IP
  literales no públicas y nombres locales y dejar la resolución al proxy.

## 32. Contenido generado servido en el mismo origen que el token
- **Error potencial:** servir las apps que crea el agente en el mismo origen que la ventana de chat permitiría a
  su JavaScript leer el token de `sessionStorage`.
- **Causa raíz:** mismo puerto y host = mismo origen.
- **Regla:** todo contenido generado se sirve con `CSP: sandbox` sin `allow-same-origin` (origen opaco) y el
  Gateway rechaza `Origin: null`; se prueba en un navegador real.

## 33. Cambiar de versión de la distribución con nombres de paquete fijos
- **Error:** el build sobre 26.04 falló: `linux-modules-extra-*` ya no existe.
- **Causa raíz:** Ubuntu 26.04 movió los controladores extra a `linux-modules-*`; el script daba por hecho el
  nombre de 24.04. Además, el `debootstrap` del host no tenía guion para la versión nueva.
- **Regla:** al subir de versión, comprobar cada paquete contra el índice de la versión destino antes de
  construir, y resolver por existencia (`apt-cache show`) los nombres que cambian; usar el guion `gutsy` de
  debootstrap cuando falte el de la versión.

## 34. Interpretar "quita las dependencias" sin confirmar qué se quita
- **Error:** se planeó retirar las apps y la ventana de chat al leer "que salga por Telegram, quita las otras
  dependencias"; el dueño quería conservarlas y reforzarlas.
- **Causa raíz:** una orden ambigua de borrado se trató como clara.
- **Regla:** quitar funciones existentes solo con orden explícita sobre cada una; ante la duda, añadir (Telegram
  como canal más) y conservar. Pedir funcionalidad no autoriza retirar lo que ya funciona.

## 35. Macros de registro que chocan con métodos del mismo nombre
- **Error:** `tracing::info!(x = value.as_str())` no compilaba: dentro de la macro `as_str` se resolvía contra el
  trait `Value` de `tracing`.
- **Causa raíz:** la macro importa sus traits en el ámbito de los argumentos.
- **Regla:** calcular los valores fuera de la macro y pasar variables simples.

## 36. Healthcheck que sigue redirecciones
- **Error:** el healthcheck de nginx de Invoice Ninja (`wget -O /dev/null /`) marcaba el contenedor `unhealthy`:
  la app responde 302 hacia su URL pública (TLS en el host), que desde dentro no existe.
- **Causa raíz:** se comprobó la página final en vez de la respuesta del propio servicio.
- **Regla:** un healthcheck juzga solo el servicio que vigila (`wget -S --spider` y aceptar 2xx/3xx; un 502 del
  backend sigue siendo fallo) y se prueba en vivo, no solo con `compose config`.

## 37. Ajustes de prueba que el producto no ve
- **Error:** tras un respaldo, `openclaw-apps` rearrancó Supabase sin el override del entorno de prueba (CA del
  proxy, límite de archivos) y el pooler quedó `unhealthy`.
- **Causa raíz:** el override se añadía solo en las llamadas del script de prueba, no en la configuración de la app.
- **Regla:** lo que la prueba necesita se escribe donde el producto lo lee (`COMPOSE_FILE` del `.env` de la app),
  para que cualquier camino (respaldo, restauración, reinicio) use lo mismo.

## 38. Software comercial dentro de un ISO
- **Error potencial:** meter REAPER en el ISO o instalarlo sin aceptar su licencia.
- **Causa raíz:** REAPER es comercial (evaluación de 60 días); su distribución y uso dependen de esa licencia.
- **Regla:** el ISO no lo trae; un asistente lo descarga del sitio oficial solo tras escribir `ACEPTO`, lo instala
  por usuario, guarda la suma SHA-256 y permite exigir una (`REAPER_SHA256`). Si el host de descarga no es
  alcanzable desde el entorno de construcción, se dice y no se inventa la suma.

## 39. ACL que desaparecen en el live
- **Error:** la autoprueba del ISO estudio falló en `studio-share`: los archivos del agente no eran escribibles por
  el escritorio. La carpeta tenía ACL por defecto en el árbol de construcción, pero no en el sistema arrancado.
- **Causa raíz:** `mksquashfs` no guarda los ACL (`system.posix_acl_*`) y el overlay del live los rechaza
  (`setfacl: Operation not supported`), así que ni el archivo ni `tmpfiles` al arrancar podían ponerlos.
- **Regla:** compartir entre usuarios con grupo + setgid + `umask 007` en cada proceso que escribe (opción `umask`
  del servidor MCP, lanzador de REAPER), no con ACL; reproducir el montaje del live (squashfs + overlay sobre
  tmpfs) antes de dar por buena una suposición sobre el sistema de archivos.
