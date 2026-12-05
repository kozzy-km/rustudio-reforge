# Auditoría de rendimiento y bug de ventanas flotantes

Estado:

- **§1 (bug de ventanas flotantes): ARREGLADO** en esta rama, con tests.
- **§2.E1 (medición): HECHO** — el profiler ahora mide el chrome del editor
  (scopes + contadores), y hay un kit reproducible para medir en un place
  grande. Ver §3.
- **§2.A / B / C / D / F: pendientes**, siguen siendo propuesta. Se harán en
  turnos posteriores, cada uno como PR independiente y **justificado por una
  captura** tomada con el kit de E1.

Todo lo de abajo está verificado leyendo el código de la rama (`b116bdc`, ya con
el PR #11).

---

## 1. Bug de las ventanas flotantes (la captura a mitad del arrastre)

### Síntoma
- Al mover una ventana flotante, el marco/sombra aparece **"multiplicado"**
  (varias copias fantasma detrás).
- Los elementos del **Explorer no se ven** en modo ventana (antes sí).

### Causa raíz (confirmada) — regresión del PR #9, no de los arreglos de FPS
Un panel flotante se dibuja por `Viewer { window: None }` (`src/app.rs:6470`),
así que pasa por `Viewer::ui`, que llama `panel_fx::enter(ui, tab.key())`
**cada frame** y enruta el cuerpo por `docked_panel` (`src/app.rs:4586,4613`).

Pero la lista de paneles "vivos" que recibe `panel_fx::tick` solo incluye los
paneles **anclados** (dock):

```rust
// src/app.rs:6918
let live: HashSet<&'static str> =
    self.dock.iter_all_tabs().map(|(_, tab)| tab.key()).collect();
crate::panel_fx::tick(&ctx, &live, |key| self.ed.take_panel_paint(key));
```

Una ventana flotante **no está en el dock**, por lo que su key **no está en
`live`**. Entonces `panel_fx::tick` (`src/panel_fx.rs:147`) la trata como
"cerrada" **cada frame**:

1. La quita de `entered` y le añade un **ghost que se desvanece** → una copia
   fantasma por frame. Como arrastrar pide repintado continuo, se acumulan
   varias copias en posiciones anteriores ⇒ el efecto **"multiplicado"**.
2. Al frame siguiente `enter` no la encuentra en `entered`, reinicia el ramp de
   entrada ⇒ opacidad atascada en ~10 % (`panel_fx::opacity` arranca en 0.1)
   ⇒ el Explorer parece **vacío**.

El chrome (título) sí se ve porque se dibuja fuera de `docked_panel`, a opacidad
completa; solo el cuerpo (los items) queda al 10 %.

### Qué más se ve afectado
**Todos los paneles que usan `panel_fx::enter` y `docked_panel`**: Explorer,
Properties y Output, en modo ventana flotante. La razón por la que en tu captura
Properties se ve bien es que estaba **anclado** (en `live`); si la flotaras,
tendría el mismo problema. El 3D, los tabs de documento y el editor de scripts
no usan `panel_fx::enter`, así que no se ven afectados.

### Arreglo aplicado
La lista de "vivos" se construye ahora en una función propia, testeable, que
incluye **dock + ventanas flotantes** (`src/app.rs`, `live_panel_keys`):

```rust
pub(crate) fn live_panel_keys(
    dock: &egui_dock::DockState<Tab>,
    floating: &crate::mobile_windows::MobileWindowManager,
) -> std::collections::HashSet<&'static str> {
    let mut live: std::collections::HashSet<&'static str> =
        dock.iter_all_tabs().map(|(_, tab)| tab.key()).collect();
    live.extend(floating.windows().iter().map(|w| w.tab.key()));
    live
}
```

y `finish_frame` la usa: `let live = live_panel_keys(&self.dock, &self.mobile_windows);`.

- El panel flotante se considera "presente": `tick` **no** lo marca como cerrado
  (sin ghosts), `entered` persiste (ramp completo, items visibles), y la caché del
  panel se conserva.
- Las ventanas **minimizadas** siguen en `windows()`, así que también conservan
  su entrada y su caché: minimizar al riel no es cerrar.
- La animación real de cierre (Dock Back / Close) la sigue haciendo
  `mobile_windows::paint_exiting` con su propio ghost, así que no se pierde nada.
- No toca el render ni el viewport: cero riesgo de pérdida de calidad de preview.

### Protección contra una regresión que el arreglo habría introducido
Antes del arreglo, un panel flotante estaba siempre "entrando", así que
`docked_panel` tomaba la ruta de **dibujo simple** (una tessellation). Con el
arreglo, un panel flotante ya asentado pasaría a la ruta de **captura** de la
caché: como la geometría de la ventana cambia en cada frame del arrastre, la
caché nunca acierta y se pagaría una **segunda tessellation por frame** — justo
el coste que el PR #11 eliminó para el header animado.

Por eso `mobile_windows::show` ahora publica **movimiento de UI** mientras una
ventana se arrastra, se redimensiona, tiene un spring en marcha o se está
disolviendo (`chrome_springs_moving` + `motion::mark_ui_anim`):

- el panel alojado se dibuja **una vez** por frame, sin captura (mismo coste que
  antes del arreglo);
- y de paso el viewport 3D puede reutilizar su textura de escena cacheada
  mientras solo se mueve el chrome, que es exactamente para lo que existe la
  señal (PR #11). Solo reutiliza si la firma de la escena no cambió, y nunca
  durante Play.

Cuando todo está asentado el flag es `false`, así que no pide frames extra.

### Tests del arreglo
- `src/app.rs`, `mod panel_liveness_tests` (4 tests): un panel flotante cuenta
  como abierto (Explorer, Properties y Output), uno minimizado también, uno
  anclado sigue contando, y uno **realmente cerrado** desaparece de `live` (para
  que el fundido de salida siga ocurriendo).
- `src/panel_fx.rs` (2 tests nuevos): un panel que sigue dibujando cada frame con
  su key en `live` termina su ramp a opacidad completa y **nunca** genera ghost;
  y el modo de fallo que se elimina queda documentado como contrato — una key
  ausente de `live` genera **un ghost por frame** (las copias "multiplicadas").
- `src/mobile_windows.rs` (2 tests nuevos): `chrome_springs_moving` solo reporta
  movimiento mientras algo se mueve (incluido el overshoot del spring, que cuenta
  como asentado), y un paso flotante en movimiento publica la señal de UI que
  `panel_cache` lee al frame siguiente.

CI: `panel_liveness_tests::`, `panel_fx::`,
`mobile_windows::tests::chrome_springs`,
`mobile_windows::tests::a_moving_floating_pass`
(`.github/workflows/android-apk.yml`).

---

## 2. Auditoría de rendimiento (sin pérdida de calidad)

El motor ya está bastante maduro: culling de frustum + oclusión, LOD,
instancing, batching estático/dinámico con reconstrucción limitada por tasa,
GC de Luau incremental con presupuesto por frame, calidad automática adaptativa
con histéresis, y formato HDR reducido en móvil (`scene_hdr_format`). Las
propuestas atacan lo que **queda**, sobre todo trabajo por frame en edición y
coste de CPU/GPU en escenas grandes.

### A. Trabajo por frame en edición que se puede omitir (ganancia alta, riesgo bajo)

- **A1. Bloque de pintado sin gatear (`src/viewport.rs:1619–1660`).** El early-out
  `reuse_ui_anim` de PR #11 está dentro de `draw_world` (2436), pero este bloque
  sigue corriendo cada frame aunque solo se mueva el chrome: `hover_pick`,
  `handles`, `sync_view_draws`, `grid_lines`, `frame_lighting`, y el envío
  `scene.set_frame`. Gatearlo con `!reuse_ui_anim` (recalculando
  `scene_sig = doc.journal_end + cam.pos + cam.forward`) omite todo ese trabajo
  de preparación en frames de pura animación de UI. El frame ya se omite
  visualmente, así que reutilizar la escena del frame anterior es seguro.
  *Nota:* hay que verificar que `sync_view_draws` no alimente también el
  `wire_frame` del frame saltado (ver A3).

- **A2. `frame_lighting` completo en cada frame de edición**
  (`game_view.rs:3599`): `sync_sky`, `sync_indoor`, `sync_studs`, gather de luces
  con culling de frustum y cálculo de cascadas de sombra. En una escena estática
  sin cambios esto es trabajo repetido. Cachear el resultado por
  `(journal_end, firma de cámara, perfil de calidad)` y reutilizarlo cuando no
  cambie nada. Ganancia notable en escenas con muchas luces.

- **A3. `wire_geometry` cada frame** (`viewport.rs:1810`). Los gizmos, cajas de
  selección y rejilla se reconstruyen aunque nada se mueva. Cachear por
  `(selección, journal_end, cámara, rejilla)`; en frames de chrome estático el
  `wire_frame` puede reutilizarse (el render del frame se omite de todos modos).

- **A4. `grid_lines` reconstruida cada frame** (`viewport.rs:1830`). La rejilla
  solo depende de `grid_size`. Cachear el `Vec<LineVertex>` por `grid_size` en vez
  de regenerarlo cada frame.

- **A5. `draw_view_gui` reconstruye los batches de GUI cada frame**
  (`game_view.rs:2599`, `world_batches.clear()`). Solo es necesario si hay GUI
  animada, partículas o beams vivos. Cuando la escena es estática y no hay
  efectos animados, reutilizar los batches (gate por `journal_end` + firma de
  efectos). Hay que conservar el `clear()` cuando sí hay partículas/beams para no
  acumular geometría.

### B. Coste de CPU/GPU en escenas grandes (ganancia alta, riesgo medio)

- **B1. `frame_lighting::gather` recorre las luces cada frame.** En lugares con
  miles de luces el gather + culling es O(n). Mantener un índice espacial
  (grid/celdas) de luces y consultar solo las celdas visibles por el frustum,
  actualizado por marks del journal. Reduce el coste de iluminación en proyectos
  grandes sin tocar la calidad.

- **B2. Reconstrucción estática y escaneo de partes "quiet".** Ya está limitada
  por tasa (`last_rebuild`), pero en un lugar enorme el escaneo de qué partes
  pasaron de dinámicas a estáticas puede ser costoso. Confirmar que el escaneo es
  incremental (solo partes marcadas por el journal) y no un barrido completo del
  documento cada intervalo.

- **B3. Subida de buffers de instancias.** `instance_buf` se reescribe con las
  instancias dinámicas cada frame (`render.rs:6839`); el buffer solo crece
  (next_power_of_two), bien. Verificar que las instancias **estáticas** no se
  resuban cada frame (deberían quedar en buffers estáticos y solo subirse las
  dinámicas). Si se resube todo, separar el upload estático del dinámico.

### C. UI / egui (ganancia media, riesgo bajo)

- **C1. `exit_fx::tick` clona los shapes del Foreground cada frame**
  (`src/exit_fx.rs:117`) solo para detectar cierres. En escenas con mucha UI esto
  es una asignación/clonado por frame. Optimización: rastrear presencia por layer
  (p. ej. un hash de la lista de layers con shapes) y clonar únicamente cuando un
  layer desaparece, no cada frame.

- **C2. Paneles flotantes usan `docked_panel` (capture/replay).** El arreglo de §1
  ya añade el marcado de `ui_anim` durante el arrastre/redimensión/spring, así que
  la doble tessellation durante el movimiento **ya no ocurre**. Lo que queda por
  valorar (medir antes con `ui_floating_body` vs `panel_capture`) es dibujar el
  cuerpo flotante **directamente**, sin captura, incluso en reposo: la ventana ya
  tiene su propio chrome y no necesita la caché de panel anclado. Ganancia
  esperada: una tessellation menos al asentarse y menos memoria de snapshots.

### D. Luau (ganancia media, riesgo bajo)

- **D1. `gc_full` en momentos sensibles.** `gc_full` hace un ciclo completo
  (puede ser un pico de varios ms). Confirmar que solo se llama al cambiar de
  lugar / `onTrimMemory` y nunca durante juego o arrastre. El `gc_step`
  incremental ya está bien presupuestado (`runtime.rs:7883`); no tocarlo.

- **D2. Scheduler por frame.** Verificar que `Runtime::step` no dispare eventos
  innecesarios cuando no hay scripts activos (p. ej. Heartbeat sin conexiones).
  El profiler de scripts (`script_profiler.rs`) ya permite medir; usarlo para
  confirmar antes de cambiar.

### E. Medición (hacer primero para no optimizar a ciegas)

- **E1. Usar el profiler integrado — HECHO, ver §3.** El profiler ya existía,
  pero el **chrome del editor estaba casi invisible**: `Cat::Ui` tenía unos pocos
  scopes (dock, los tres paneles grandes, ribbon) y **ningún contador**, y las
  ventanas flotantes se dibujaban **después** de que el scope `dock_panels` se
  cerrara, así que no aparecían en ningún scope. Una captura podía decir
  "16 ms de UI" sin poder decir de qué parte. E1 cierra ese hueco; no optimiza
  nada todavía.

### F. Soporte de 32 bits (futuro, no ahora)

- El formato HDR ya cae a `Rgba8Unorm` cuando no hay float RTs
  (`scene_hdr_format`), y la calidad automática reduce detalle. Para 32-bit el
  cuello será **memoria** (texturas, buffers, heap de Luau). Cuando se aborde:
  presupuestar memoria de texturas/atlases, limitar el tamaño de
  `instance_buf`/buffers estáticos, y vigilar el heap de Luau (el `gc_step` ya
  tiene umbral de 32 MB). Esto es fase posterior, como pediste.

---

## 3. E1 aplicado: qué se añadió y cómo se usa

### Instrumentación (sin cambios de comportamiento)

Scopes nuevos, todos `Cat::Ui` (tabla completa y comentada en `src/ui_profile.rs`):

| scope | archivo | qué cubre |
|---|---|---|
| `panel_capture` | `panel_cache.rs` | **fallo** de caché: dibujar + retessellar |
| `panel_anim_draw` | `panel_cache.rs` | dibujo sin captura mientras el chrome anima |
| `panel_windows` | `app.rs` | ventanas nativas emergentes (una por ventana del SO) |
| `ui_floating_windows` | `mobile_windows.rs` | todo el paso de ventanas flotantes |
| `ui_floating_body` | `mobile_windows.rs` | el dibujo de los paneles alojados |
| `ui_floating_exit` | `mobile_windows.rs` | fundidos de cierre / minimizado |
| `panel_fx_tick` | `panel_fx.rs` | el diff abierto/cerrado de cada frame |
| `panel_fx_ghosts` | `panel_fx.rs` | clonar + fundir el último paint del panel |
| `ui_exit_fx` | `exit_fx.rs` | el fundidor de capas completo |
| `ui_exit_fx_capture` | `exit_fx.rs` | fotografiar las capas Foreground |
| `ui_exit_fx_fade` | `exit_fx.rs` | fundir las superficies que salen |
| `ui_counters` | `ui_profile.rs` | el coste del propio muestreo |

`panel_replay` (acierto de caché) ya existía: ahora su **ratio** contra
`panel_capture` dice si la caché está funcionando en un place grande.

Contadores nuevos (`src/ui_profile.rs`, publicados en `finish_frame` después de
los fundidores): `dock tabs`, `floating windows`, `floating windows minimized`,
`popped-out windows`, `panel snapshots`, `panel ghosts`, `exit ghosts`,
`ui animating`. Son **estado muestreado**, no acumuladores: con el profiler
apagado `sample()` vuelve tras una sola carga atómica (~1 ns), así que no hay
coste añadido en el camino caliente.

Lecturas clave:

- `panel ghosts` que **no baja** mientras arrastras una ventana = el bug de §1.
  Debe ser 0 para una ventana que solo se mueve.
- `panel snapshots` en 3 con `panel_replay` dominando `panel_capture` = la caché
  funciona. Lo contrario con el editor quieto es una regresión.
- `ui animating` en 1 explica los fallos de caché: mientras el chrome se mueve, la
  geometría del dock cambia cada frame y los paneles se redibujan a propósito
  (PR #11).

### Kit de medición reproducible

- **`tools/perf/gen_place.py`** — genera un place grande **determinista**
  (`.rbxlx`): `--preset small|medium|large|huge` o `--parts/--blocks/--lights/
  --moving/--scripts`. Partes con formas, materiales, colores, tamaños y
  rotaciones variados (partes idénticas se instanciarían en un solo draw y
  esconderían el coste), agrupadas en Models, con luces, partes sin anclar para
  el solver, workers Luau con Heartbeat, y un **script de cámara fija** para que
  dos capturas sean comparables. `--preset large` = 60 000 partes, 400 luces,
  42 MB, en menos de un segundo.
- **`tools/perf/measure.py`** — captura, resume y compara:
  - suma el coste *self* por categoría y da el **total de UI** y su porcentaje
    del frame, con los scopes del chrome ordenados por coste y sus contadores;
  - hace **A/A primero** (dos capturas del mismo binario) para medir el ruido de
    la máquina, y **rechaza** declarar una mejora que quepa en ese ruido;
  - lee el `verdict` del CLI (`--profile-diff`), nunca inventa su propio test de
    significación;
  - avisa si la captura se tomó con `--no-ui` (el chrome nunca se dibujó, así que
    el total de UI no es el coste del editor).

Ambos tienen `--self-test`, que corre en CI sin GPU, sin display y sin place.

### Receta

```sh
python3 tools/perf/gen_place.py --preset large --out /tmp/perf-large.rbxlx
python3 tools/perf/measure.py --bin rustudio --place /tmp/perf-large.rbxlx \
    --out /tmp/e1 --mode play --seconds 10 --instr --aa
```

**Trampa importante:** `--headless` solo es legal con `--no-ui`, y `--no-ui` no
dibuja los paneles. Para medir el chrome hay que capturar **con la UI activa** y
sin `--headless`; `--profile-capture` relanza la app dentro de gamescope en Linux,
así que no hace falta display. Mejor aún un **place real**: `place_a`, `place_b`,
`place_c` son los que ya usa el gate de `tools/fidelity/fidelity.py perf`.

Detalle completo en `docs/PROFILING.md` («Measuring the editor chrome (E1)»).

### Regla de aceptación para las fases siguientes

Ninguna optimización de A/B/C/D entra sin:

1. una captura **antes** en un place grande que muestre el coste en el scope que
   se quiere atacar (no "creo que está ahí");
2. una captura **después** del mismo place, misma cámara, mismo `--window`,
   mismo modo, con `--instr`;
3. un A/A que demuestre que la máquina es lo bastante silenciosa, y un
   `verdict` del CLI que no sea `noise`;
4. **cero** scopes con `verdict: slower` sin explicación, y los contadores del
   chrome sin cambios inesperados (p. ej. `panel ghosts` > 0 en reposo);
5. los tests de UI/fidelidad y el gate de fps existentes en verde, sin pérdida de
   calidad de preview.

---

## 4. G — coste por píxel: por qué el visor maximizado baja a 50 fps

### La medición del usuario (Moto G85 5G, Adreno 619, Android)

Mismo lugar vacío (Baseplate), misma cámara, misma sesión, preset *Custom*:

| Paneles | Visor (px físicos aprox.) | Píxeles | FPS | ms/frame |
|---|---|---|---|---|
| Explorer + Properties acoplados | 415 × 459 | ~0,19 M | **120** | 8,3 |
| Paneles minimizados | 1490 × 459 | ~0,68 M | **50** | 20,0 |

(El tamaño lógico del visor se multiplica por la densidad del teléfono; lo que
importa es la **proporción**: ×3,6 píxeles → ×2,4 tiempo de frame.)

Ajuste lineal de esos dos puntos: **~3,8 ms fijos + ~10,5 ms por Mpx**. Es
decir: el coste dominante es **por píxel**, no por frame ni por instancia.

Consecuencias inmediatas:

- **A1–A5 no pueden explicar esto.** Son trabajo por frame (CPU); si el coste
  fuera por frame, minimizar paneles no cambiaría nada.
- Para 60 fps (16,67 ms) el presupuesto es ~1,23 Mpx frente a los ~1,54 Mpx del
  visor maximizado ⇒ hace falta una reducción de **~9 % lineal**, no de la
  mitad. Es un recorte leve, no un visor borroso.

### Las tres causas concretas en el código

1. **`game_view.rs`: el techo de píxeles de Android solo se aplica en Play.**
   La rama era `else if cfg!(android) && self.is_playing() && scale >= 0.999`
   (tope `MOBILE_PLAY_MAX_PX = 1_250_000`, clamp 0,55–1). El otro techo,
   `is_powervr` (600 000 px), nunca dispara en Adreno. Resultado: **en Edición,
   sobre Adreno, el visor renderiza a resolución nativa completa sin techo**.
2. **`quality.rs`: `Automatic` apunta a 34 ms (~29 fps) hasta el nivel 13.**
   Con 20 ms el perfil automático está *satisfecho* e incluso puede subir de
   nivel. Nada en el sistema defendía los 60 fps. Y el usuario estaba en
   *Custom*, donde `quality_profile()` devuelve `None` ⇒ el perfil ni corría.
3. **`postfx.rs`: el coste de los post-efectos crece con la resolución.**
   `post_fx_scale = sqrt(px / 2_073_600)` alimenta `studio_sun_rays_taps`
   (hasta 12 taps radiales) y `studio_blur_params` (hasta 7 pares de taps).
   El lugar del usuario tiene Bloom + DoF + SunRays + Atmosphere.

### G2 aplicado — gobernador adaptativo de resolución

`rustudio_render::quality::AdaptiveScale`: una máquina de estados pura, con la
misma forma que `Automatic` pero cambiando **píxeles** en vez de **detalle**.

| Parámetro | Valor | Por qué |
|---|---|---|
| Objetivo | 16,67 ms (60 fps) | el criterio del usuario |
| Banda muerta | 13,0 – 17,3 ms | dentro de ella no se toca nada |
| Paso abajo | ×0,92 lineal (−15 % px) | ~1 s de 50 fps ⇒ recupera 60 |
| Paso arriba | ×1,04 lineal (+8 % px) | subir es la dirección arriesgada |
| Evidencia abajo | 20 frames (~0,33 s) | reaccionar rápido a una caída |
| Evidencia arriba | 150 frames (~2,5 s) | devolver píxeles solo con margen sostenido |
| Asentamiento | 45 frames tras cambio/resize | `ensure_target` realoca texturas |
| Suelo | 0,5 lineal (¼ de los píxeles) | más abajo manda el perfil de detalle |

Lo que **no** hace, y está cubierto por tests:

- Nunca supera el ajuste *3D resolution* del usuario: ese es el techo, esto es
  un multiplicador por debajo.
- Solo escala el target 3D. Texto, ribbon y paneles siguen a resolución nativa.
- Solo actúa si el frame es **render-bound** (`render_avg > 0,625 × frame_avg`).
  Un frame limitado por CPU (Luau, física, un Explorer enorme) no se contesta
  con menos píxeles: sería emborronar gratis.
- Un dispositivo que ya mantiene el objetivo a resolución nativa **nunca se
  mueve de 1,0**. En escritorio el ajuste viene *off* por defecto.
- Frames de textura cacheada, de tamaño retenido durante una animación, de
  inactividad y absurdos no son muestras.
- Un cambio de tamaño del target reinicia la ventana de evidencia: los frames
  viejos describen otro trabajo.
- Un `view_render_size` explícito está exento: los selftests de iluminación y
  bloom proyectan sobre esos píxeles exactos y comparan contra Studio.
- El tamaño retenido durante una animación (`hold_size`) se aplica *después* del
  multiplicador, así que el gobernador no pelea con el arreglo del PR #11.

**Dos trampas que el gobernador tuvo que rodear** (encontradas leyendo el
código, no supuestas):

1. **En Edición el repaint es bajo demanda.** `src/app.rs` (`finish_frame`)
   duerme hasta **300 ms** entre frames cuando no hay nada pendiente. Un
   intervalo de 300 ms *no* es un visor a 3 fps: es un visor ocioso. Por eso el
   gobernador exige evidencia de render (`render_avg > 0,625 × frame_avg`) y
   nunca usa el intervalo solo. Test: `an_idle_edit_viewports_long_gaps_are_not_pressure`.
2. **En el preset *Custom* no había timing GPU.** `gpu_timing::set_automatic`
   solo se activaba con `frame.quality.is_some()`, y *Custom* devuelve `None`
   ⇒ `last_scene_ms()` era siempre `None`, justo en la configuración donde se
   tomaron las medidas del teléfono. Se añadió `gpu_timing::set_scene_wanted`
   (2 timestamps por encoder, el mínimo) y `quality_cpu_ms` ahora se mide en
   todos los presets como respaldo cuando el driver no soporta timestamps.
   La semántica de `Automatic` no se tocó.

Ajuste nuevo en **Settings → Performance → Adaptive 3D resolution**
(*Adaptive* / *Off (always native)*), env `RUSTUDIO_PERF_ADAPTIVE_RES`,
**on por defecto en Android, off en escritorio**. Traducido a los 9 idiomas.

Medición: contadores nuevos `3D adaptive scale` y `3D target pixels`
(`Cat::Render`), visibles en el reporte del perfilador junto a `render items`.
`1.0` = el visor está en el ajuste del usuario; por debajo, el gobernador está
sosteniendo el frame rate.

Tests: **13 nuevos** en `quality.rs` (24 en el módulo), más 2 en
`rustudio_settings.rs`. CI corre `cargo test -p rustudio-render --lib quality::`
en cada build, con la guarda de "filtro vacío" para que un módulo renombrado no
pase en silencio.

### Pendiente dentro de G

- **G1** — medir en el dispositivo con el kit de E1, visor chico vs grande, y
  separar carril GPU de carril CPU con `--instr`.
- **G3** — perfil de calidad móvil orientado a 60 fps con histéresis (hoy
  `TARGET_MS` sigue siendo el de Studio en Windows: 34 ms hasta el nivel 13).
- **G4** — taps y resolución de post-FX según perfil (los taps de SunRays y del
  blur crecen con `post_fx_scale` aunque el perfil sea bajo).
- **G5** — overdraw de grid/baseplate en visores grandes.

---

## 5. H / G3 / G4 — que la optimización sirva en cualquier dispositivo

La pregunta fue: *¿esto se aplica en todos los dispositivos?* La lógica del
gobernador sí (mide tiempo de frame, no tiene nada del Adreno 619), pero había
tres huecos concretos. RForge es **Android-only**, así que el default de Android
ya era el correcto: no hace falta activarlo en escritorio.

### H2 — el suelo ahora depende de la clase de dispositivo

Antes el suelo era 0,5 lineal (¼ de los píxeles) para todos. Eso puede no
alcanzar en una GPU débil, y en una potente nunca se toca.

| Clase | Suelo | De dónde sale |
|---|---|---|
| Capaz | **0,5** lineal (¼ px) | el valor de G2, sin cambios |
| Débil | **0,35** lineal (~1/8 px) | el mismo clamp que la ruta PowerVR ya usaba |

La clase la decide `GpuCaps::weak_reason()`, que ya existía: adaptador por
software, backend OpenGL ES, PowerVR, Intel pre-Skylake, o límites downlevel.
En el Moto G85 5G con Vulkan **no** es débil ⇒ sigue con 0,5. Un teléfono que
cayó a GLES por el guard de Vulkan sí lo es ⇒ puede llegar a 0,35.

**"Mínimo pero no tanto" queda garantizado por construcción**: el gobernador
baja de a 8 % y solo sigue mientras el frame siga pasado de objetivo. Un
dispositivo débil que llega a 60 fps en 0,6 nunca se acerca al suelo profundo.
El suelo extra es margen que solo se gasta cuando el shallow no alcanzó.
`RUSTUDIO_LOWEND=0` devuelve los píxeles al instante.

### G3 — `Automatic` por fin defiende 60 fps

`TARGET_MS` es la tabla de Studio en Windows: **34 ms (~29 fps) hasta el nivel
13**. Con 20 ms el perfil automático estaba *satisfecho* y hasta subía de nivel.
Nada defendía los 60 fps.

Se añadió `FrameTarget`:

| | Studio (escritorio) | Smooth60 (Android) |
|---|---|---|
| Objetivo por nivel | 34 → 19 ms | **16,67 ms en los 21** |
| Piso del upshift | 17,5 ms | **13,0 ms** |
| Umbral de bajada rápida | 60 ms | **33 ms** |

El piso del upshift importa tanto como el objetivo: con el de Studio (17,5 ms)
el controlador volvía a subir a 57 fps y deshacía el trabajo. Hay un test que
contrasta las dos políticas desde el mismo estado: con 17 ms, Studio sube y
Smooth60 se queda.

La tabla de Studio queda **bit a bit igual** en escritorio, así que los tests de
paridad siguen describiendo a Studio y no a nosotros.

### G4 — SunRays era el único schedule que ignoraba el tier

`studio_sun_rays_taps(size)` no recibía `post_fx_tier`, a diferencia de bloom y
blur. Un perfil de nivel 8 pagaba igual hasta 12 muestras radiales por píxel.
Ahora el tier lo topa: **tier 0 → 3, 1 → 6, 2 → 9, 3 → 12**. En tier 3 no cambia
nada, así que los números de paridad con Studio siguen siendo exactos.

Esto **compone** con el gobernador en vez de duplicarlo: `post_fx_scale` se
calcula sobre el target *ya renderizado*, así que un visor que el gobernador
recortió pide menos taps por su cuenta.

Lo que **no** se hizo, a propósito: en el preset *Custom* `post_fx_tier` sigue en
3. Bajarlo apagaría DoF y SunRays (están gateados a `tier >= 3`), y *Custom* es la
promesa documentada de "el control total queda en manos del usuario". En Custom
el que trabaja es el gobernador de resolución, no un apagado silencioso de
efectos.

### Empaquetado — un APK, un ABI, nombre honesto

`rforge-v<versión>-universal-release.apk` → **`rforge-v<versión>-arm64-release.apk`**.
El nombre viejo prometía todos los dispositivos y entregaba arm64 + x86_64 sin
nada de ARM de 32 bits. La mitad x86_64 solo servía a emuladores y Chromebooks
Intel, y le costaba a cada teléfono una segunda copia de la librería nativa.

- El job `universal-apk` pasa a `release-apk`, repack de una sola entrada.
- El verificador exige que `lib/arm64-v8a/` sea la **única** carpeta de ABI.
- El build de x86_64 sigue corriendo y sube `raw-apk-x64` (artifact de 1 día) para
  poder instalar en un emulador; no es parte del release.
- El updater in-app elige el primer asset `.apk`, así que el rename no lo rompe.

Archivos de Windows eliminados: `tools/windows/` (4 scripts), `assets/icons/rforge.ico`,
el bloque `winresource` de `build.rs` y su build-dependency (con `Cargo.lock`
actualizado: se fueron `winresource` y `toml 1.1.8`, que quedó huérfano). Las 29
ramas `cfg!(windows)` que quedan son cosas como `explorer` vs `xdg-open`: en
Android son código muerto en compilación, no cuestan un byte ni un ciclo, y
sacarlas es un diff grande sin ganancia de FPS. Quedan para una limpieza aparte.

---

## 6. I — la regresión de las animaciones (causa raíz y arreglo)

Después del PR #14 volvieron las caídas al animar el header (UI/Avatar/Script) y
al minimizar Explorer/Properties/Console. **La causa era mía, del PR #14**, y son
tres cosas independientes.

### Causa 1 — G3 volvió a `Automatic` gatillo fácil, y las animaciones lo alimentaban

Las frames de una animación de chrome son lentas *por la animación*, no por el
mundo. El gobernador de resolución ya las filtraba (`!ui_only_frame`);
**`Automatic` no**. Con la tabla de Studio (34 ms) una frame de 35 ms no disparaba
nada; con la de 60 fps (16,67 ms) sí, y por encima de 33 ms entraba la bajada
rápida de 5 frames.

Simulación de 6 clics por las pestañas, ráfagas de 8 frames a 35 ms:

| Política | Bajadas de detalle | Nivel final |
|---|---|---|
| Studio | 0 | 11 |
| Smooth60 (PR #14) | **4** | **1** |

Cada bajada cambia el divisor de tiles de sombra y la pirámide de bloom, o sea
**reasigna targets en medio de la animación**. Ese era el stutter, y además se
llevaba el detalle al nivel 1 sin que nadie lo pidiera.

**I1** — `Automatic::observe_gated(ms, render, representative)`: una frame que no
renderizó el mundo no es evidencia, y arma una ventana de asentamiento
(`CHROME_SETTLE = 30`) porque la primera frame en calma incluye la reasignación
one-off del target. Con esto, las dos políticas dan **0 bajadas** en el mismo
escenario.

**I4** — `MIN_STEP_GAP = 30` frames entre pasos. La bajada rápida se evaluaba
*antes* de la guarda de cooldown, así que podía disparar cada 5 frames. Ahora
200 frames a 90 ms producen 4 pasos en vez de ~40.

### Causa 2 — los timestamps de GPU estaban prendidos para siempre

`set_scene_wanted(true)` hacía que `gpu_timing::end_frame` resolviera las queries
con un **segundo `queue.submit`**, mapeara un buffer de readback y llamara
`device.poll` **en cada frame renderizada**. En el preset Custom eso antes estaba
apagado: era costo puro agregado por mí.

**I2** — `AdaptiveScale::wants_gpu()`: las queries se arman solo cuando hay una
decisión que tomar (media de frames por encima del objetivo). Medido en
simulación: **0 de 1200 frames armadas** en una sesión en calma con animaciones
periódicas; 86 de 200 cuando de verdad está por encima del objetivo.

Dos precisiones honestas:

- `gpu_timing::on()` también se prende con un preset de calidad activo
  (`set_automatic`), con el profiler o con `--bench`. El ahorro es completo en
  **Custom**, que es el preset por defecto y el único donde el gobernador de
  resolución es la única perilla; con un preset activo el controlador de detalle
  ya pedía esas timestamps y eso no cambió.
- El armado se cambia **después** de leer `last_scene_ms()`, no antes: esa
  función devuelve `None` cuando las queries están apagadas, así que desarmar
  primero dejaría la muestra de la frame anterior sin consumir y la entregaría
  vieja al rearmar.

### Causa 3 — el overlay se quedó sin la línea de GPU

`last_scene_ms()` **consume** el resultado de la query. `draw_world` lo leía
primero, así que `record_frame_auto_gpu` siempre recibía `None`.

**I3** — el viewport guarda la muestra en `Game::gpu_sample` y el overlay la usa.
Los wrappers `record_frame_auto_gpu` / `push_frame_with_gpu_timing` se eliminaron:
ya no pueden ver una muestra y dejarlos era API muerta y engañosa.

### Resolución primero, detalle después

Los dos knobs actuaban en paralelo, cada uno con su propia evidencia. Ahora hay
un orden explícito, y es la razón de ser de `Automatic::gate`:

- **El detalle solo puede bajar** cuando el gobernador de resolución no tiene
  nada más que dar (`exhausted()`): está en el suelo, apagado, o lleva
  `RES_STALL_FRAMES = 150` frames por encima del objetivo sin poder moverse.
- **El detalle solo puede subir** cuando el visor volvió a resolución nativa
  (`at_native()`). Los píxeles se devuelven antes que los efectos.

Por qué ese orden: los píxeles son continuos, baratos de cambiar y no apagan
nada; un paso de detalle reasigna targets de sombra y bloom y apaga efectos
enteros. La válvula de `stalled` cubre al driver sin timestamp queries, donde la
evidencia de render nunca llega: sin ella, ninguno de los dos knobs se movería.

### I5 — presupuesto de píxeles aprendido (la parte proactiva)

Lo que faltaba para que "más compleja la escena, menos resolución" no tuviera una
caída visible de ~2 s: el gobernador aprende **cuántos píxeles aguanta este
dispositivo a 60 fps** (`budget_px`), y lo aprende *bajo la escena que está en
pantalla*.

- **Al cambiar el viewport** (minimizar paneles, rotar el teléfono) la cantidad de
  píxeles que el dispositivo aguanta no cambió: cambió lo que el rect pide. La
  escala nueva se deriva al instante: `sqrt(budget / native)`. En la simulación,
  minimizar pasa de 1,0 a 0,5284 en **una frame**, no en dos segundos.
- **Al cambiar mucho la escena** (`cost_shifted`, deriva sostenida de 1,5× sobre
  `drawn_instances`): se **tira la evidencia vieja**, no se adivina una escala.
  Un borrador multiplicaba el presupuesto por `costo_viejo / costo_nuevo` y estaba
  mal dos veces: el bucle medido ya mete el costo nuevo en el presupuesto, así que
  la estimación corregía doble; y como el presupuesto se re-aprende en cada frame
  en calma, la referencia perseguía la deriva y el término **nunca disparaba**.
  Lo que un cambio de complejidad pide de verdad es evidencia fresca.
- El presupuesto sigue siendo sensible a la complejidad porque se aprende bajo la
  escena actual: en la simulación, una escena 4× más pesada pasa el presupuesto de
  1,54 M a 385 k píxeles, y eso es lo que un resize posterior acarrea.
- `native_px_seen` distingue un resize real de un paso propio. Sin eso, aplicar el
  presupuesto después de nuestro propio paso **lo deshacía** (el px renderizado
  cambia, el viewport no). Hay un test que exige descenso monótono.
- La histéresis de 1,5× evita que la resolución "respire" al orbitar: `drawn_instances`
  se mueve con la cámara todo el tiempo.

### Verificación

45 tests en `quality::` (12 nuevos). Sin cargo en el sandbox, así que cada
aserción se validó antes contra una simulación fiel de los dos controladores
(`target/sim_quality.py`, 64 checks): los 33 tests anteriores siguen pasando, y los
escenarios nuevos —animaciones, orden de perillas, presupuesto, histéresis,
válvula de stall, armado de queries— también.

---

## 7. G5 + A1–A4 — la rejilla para la cámara, y el trabajo que nadie lee

### G5 — qué costaba la rejilla

`grid_lines` emitía **siempre 258 líneas** (516 vértices), de −256 a +256 studs,
sin importar la cámara. Se dibujan como `LineList` con *alpha blending* y sin
escritura de profundidad, y `fs_line` les aplica un fade por distancia:
`1 − clamp((d − 80) / 260, 0, 1)`. O sea que **el shader ya apagaba las líneas
lejanas, pero el GPU igual las rasterizaba y mezclaba**: un fragmento con
alpha 0 cuesta el blend completo.

Medido con un proxy de píxeles mezclados (proyección + recorte al viewport +
integral del fade del shader a lo largo del segmento, `target/sim_grid.py`):

| Cámara | Líneas | Píxeles mezclados | Perceptible |
|---|---|---|---|
| La de la captura de rustudio (−55,6, 51, 4,2) | 258 → 258 | 194 232 → 187 855 (**−3 %**) | igual |
| La de la captura de RForge (−574, 52, 0) | 258 → **60** | 122 258 → **2 139** (**−98 %**) | igual |
| Cenital a 52 studs | 258 → 258 | 69 869 → 69 869 (0 %) | igual |
| Alejada (0, 400, 400) | 258 → **0** | 166 713 → **0** (**−100 %**) | igual |

**El ahorro depende de la cámara**, y eso es lo honesto: cerca del baseplate es
poco, lejos es casi todo el pase. Lo que no cambia nunca es lo que se ve.

Dos recortes, los dos invisibles por construcción:

1. **Trim a la esfera de fade.** La distancia a lo largo de una recta es convexa,
   así que la parte visible es un único intervalo: `|z − cz| ≤ √(R² − dx² − dy²)`.
   Cada línea sigue teniendo **dos vértices**, y su extremo cae exactamente donde
   `fs_line` llega a alpha 0. Hay un test que exige que cada extremo sea *o el
   original, o está sobre la esfera*, y otro que compara las constantes de
   `mech.rs` contra el texto de `shader.wgsl` para que no se separen nunca.
2. **LOD por espaciado en pantalla.** Las líneas menores a menos de
   `GRID_MIN_PX = 6` px se desvanecen (smoothstep entre 6 y 9 px, sin *popping*) y
   las mayores —cuatro veces más separadas— toman el relevo. La grilla nunca
   queda vacía.

**La parte adaptativa** es la que pediste: el espaciado se mide en píxeles
**renderizados**, no lógicos. Cuando el gobernador de resolución recorta el
target, el focal baja y la rejilla suelta detalle sola, en cualquier dispositivo,
sin una segunda perilla. Ejemplo medido: a 250 studs de altura, un target de
1080 px dibuja 230 líneas y uno de 480 px dibuja **58**. A eso se suma un sesgo
×1,5 para la clase de GPU débil. Un paso de rejilla de 0,1 studs, que antes
significaba 10 242 líneas mezcladas por frame, ahora queda acotado por el LOD sin
un tope que truncara la grilla.

### A1–A4 — el trabajo por frame que nadie lee

- **A1 + A2.** `frame_lighting` (gather de luces con culling, `sync_sky`,
  `sync_indoor`, `sync_studs`, lightgrid, lightocc, cascadas) y el **env probe**
  (raycasts en CPU) corrían **incluso en las frames que reutilizan la textura
  cacheada** de una animación de chrome. Ahora `cached_drag_tex` se decide
  primero y, si la frame va a reutilizar la textura, nada de eso se ejecuta: su
  resultado no lo lee nadie. Son exactamente las frames donde el presupuesto es
  más ajustado. `sync_view_draws` tiene la misma guarda, espejando la condición
  de `draw_world` (mismos flags, misma firma de escena, y una textura que existe
  de verdad); `terrain_dirty` queda pendiente en vez de consumirse.
- **A3.** `wire_geometry` **clonaba el registro entero** de
  WireframeHandleAdornments (cada línea, cada String) en cada frame. Ahora hay
  un contador de revisión en el registro —`AddLine`/`AddText` son estado de
  runtime que el journal no ve, así que sin él una caché congelaría los
  wireframes de un script— y la geometría se reutiliza mientras no cambien ni el
  documento ni el registro. La clave incluye el **id del documento**: dos lugares
  recién abiertos pueden compartir posición de journal.
- **A4.** La rejilla es una función pura de `(paso, vista)`, así que se cachea con
  la vista cuantizada (cámara a 1/32 stud, focal a 4 px). Un visor quieto —o uno
  donde solo se mueve el chrome— **no reconstruye nada**.

**Lo que descarté, y por qué:** cachear `frame_lighting` también en frames
frescas, keyed por firma. La superficie de entradas es ancha (sky, interior,
studs, terreno, ajustes, skybox cargado) y el beneficio es casi nulo: en reposo
el editor repinta cada 300 ms, y con la cámara en movimiento la firma cambia cada
frame, así que la caché nunca acertaría. Riesgo alto, ganancia baja: no.

### Verificación

- **11 tests nuevos** en `scene::grid_tests` y **2** en `game_view::wire_cache_tests`,
  más 2 pasos de CI con la guarda de "0 passed".
- Cada aserción se validó antes contra `target/sim_grid.py` (**21 checks, 0
  fallos**), que además mide los píxeles mezclados de la tabla de arriba.
- Contadores nuevos en el profiler: `Grid lines drawn`, `Grid rebuilds`,
  `Wireframe rebuilds`.
- Sin captura before/after en el teléfono todavía: la regla de 5 puntos de §3
  sigue pendiente, y estos números son del proxy, no del dispositivo.

---

## 8. I6 — la rampa: por qué RForge abre a 27 fps y sube recién después

El usuario comparó el **mismo lugar pesado** (pasto por defecto) en rustudio y en
RForge, mismo teléfono (Adreno 619), cámaras distintas:

| | rustudio | RForge |
|---|---|---|
| fps | 26.8 (inst 27.6, 1 % low 25.1) | **60.2** (inst 66.9, 1 % low 50.5) |
| Frame / CPU | 37.25 ms / 10.43 ms | **16.61 ms / 5.73 ms** |
| GPU | N/A (driver sin timestamps) | 13.65 ms |
| 3D Scale | 100 % (2146×677) | **50 % (1127×340)** |
| RAM | 441.4 MB | **341.5 MB** |

Y la observación que motivó este punto: *"RForge abre a 25–27 fps y sube a 60–70
cuando muevo o giro la cámara; rustudio se queda plano"*.

**No es el movimiento.** Es la rampa del gobernador, y tardaba ~21 s. El usuario
empezó a moverse durante esa rampa, así que lo vio subir "al moverse".

### La causa, medida

Con las dos capturas se ajusta el costo del lugar:
`gpu(px) = 4.93 + 22.76 ms/Mpx`, `frame = gpu + 3 ms` (present/compose),
CPU 5.73 ms constante. A 1.453 Mpx da 41 ms → 24.4 fps, que es el "abre a 25–27".
Para 60 fps hacen falta 386 000 px, o sea escala **0.514**.

Bajar de 1.0 a 0.514 en pasos de 8 % son **8 pasos**, y cada paso cuesta
45 (settle) + 32 (historia) + 20 (sobre objetivo) = **97 frames**. A 27 fps eso
son ~21 s. Simulado con el controlador real (`target/sim_ramp.py`):

| Paso | t | escala | fps |
|---|---|---|---|
| abrir | 0 s | 1.000 | 24.4 |
| 1 | 4.0 s | 0.920 | 27.8 |
| 2 | 7.5 s | 0.846 | 31.6 |
| … | … | … | … |
| 8 | **21.5 s** | **0.513** | **60.1** |

Los "65–70 de a veces" son la banda muerta: 13–17.33 ms deja quieto cualquier
cosa entre 58 y 77 fps, y con vsync apagado (Uncapped es el default en Android)
puede pasar de 60. Al girar hacia menos pasto, el costo baja y los fps suben.

### El arreglo

Dos mediciones a distinto número de píxeles **precian un píxel**, así que el
gobernador puede resolver la escala en vez de buscarla. Se ajustan dos modelos
afines y se toma la **respuesta menos agresiva** (ver `docs/MECHANICS.md`):

- el **span de GPU**, que un tope de presentación nunca recorta, menos el
  overhead no-GPU medido en el momento;
- el **intervalo de frame**, que absorbe un overhead que sí crece con los
  píxeles, pero que un tope puede aplanar en una pendiente falsa.

Cada uno se equivoca en el sentido opuesto, así que quedarse con el mayor número
de píxeles implica que ninguno puede recortar más de lo que el otro cree
necesario. Esa es toda la garantía de calidad.

| Escenario | Antes | Con I6 |
|---|---|---|
| Lugar pesado de pasto | 8 pasos, 58 fps a los **21.5 s**, escala 0.5132 | **2 pasos**, 58 fps a los **7.5 s**, escala **0.5140** |
| Lugar liviano que ya da 60 | no se toca | no se toca |
| CPU-bound (Luau/física) | no se toca | no se toca |
| Driver sin timestamps | igual | **idéntico** |
| GPU plano (los píxeles no son el costo) | pasos de 8 % | **idéntico**, 0 solves |
| Tope de presentación a 30 Hz | 0.5132 | 0.5140, 58 fps a los 8.3 s |
| Overhead proporcional a píxeles (hostil) | 0.5132 | **0.5273** (no recorta de más) |
| GPU débil, escena brutal | 13 pasos hasta 0.35 | **3 pasos** al mismo 0.35 |

Nada de esto es específico de un lugar ni del pasto: es el mismo controlador en
cualquier escena. Un visor que ya sostiene el objetivo nunca entra al estimador.

### Verificación

- `crates/rustudio-render/src/quality.rs`, módulo `tests::ramp`: **13 pruebas**
  que manejan *curvas de costo*, no tiempos constantes (una curva plana tiene
  pendiente cero y no ejercita el estimador).
- Cada aserción se validó antes contra `target/sim_i6.py`, que transcribe
  `observe()` completo — **45 checks, 0 fallos**.
- Las pruebas de calidad **existentes** se transcribieron también
  (`target/sim_i6_regress.py`): **63 aserciones, 0 fallos**, y `solves == 0` en
  todas, o sea el estimador es inerte donde no hay pendiente que medir.
- Paso de CI nuevo: *Adaptive resolution ramp unit tests*, con la guarda de
  "0 passed".
- Contador nuevo: `3D resolution solves`. En el lugar pesado debe leer 1–2, no 0.
- **Pendiente**: la captura before/after en el teléfono (regla de 5 puntos de
  §3). Estos números son del modelo ajustado a las capturas, no del dispositivo.

### Lo que deliberadamente no se hizo

- **No se tocó el pasto.** En el preset Custom (default de Android) el pasto
  está siempre en Full, y eso es lo que hace caro este lugar; reducirlo sería un
  cambio de fidelidad visible y específico de un contenido. El usuario pidió
  ajustes generales.
- **No se persistió el presupuesto aprendido entre sesiones.** El número
  aprendido es una propiedad de *esta escena*, no del dispositivo: reusarlo al
  abrir un lugar liviano lo abriría borroso, y la subida es lenta a propósito
  (~4 s por paso de 4 %), así que tardaría ~30 s en recuperar la nitidez. Con la
  rampa resuelta, volver a medir cuesta 7.5 s y siempre es correcto.

---

## 9. H — el HUD mentía, la nitidez regalada, y los tirones al cambiar de tab

Tres cosas de las capturas del 5 de diciembre (las dos son RForge ya con I6, en
dos estados distintos, no un A/B contra rustudio):

| | Paneles minimizados | Explorer + Properties |
|---|---|---|
| fps | 59.9 (1 % low 52.0) | **71.3** (1 % low 54.8) |
| Frame / CPU | 16.68 ms / 6.56 ms | 14.02 ms / 6.55 ms |
| GPU | 13.66 ms | **N/A (driver unsupported)** |
| 3D Scale | 50 % (1127×340), el suelo | 53 % (843×359) |
| RAM | 368.7 MB | **558.7 MB** |

### H1 — "driver unsupported" era falso

El mismo Adreno 619 reportaba 13.66 ms en una captura y "driver unsupported" en
la otra. **I2 apaga las queries de timestamps cuando el visor va sano** (cuestan
un segundo `queue.submit`, un readback y un `device.poll` por frame). A 71 fps no
hay decisión que tomar, así que no se arman, y el HUD leía "no hay muestra" como
"el driver no soporta". El comentario del módulo ya lo admitía.

Esto explica la intuición de *"es como que si se refrescara a veces… tal vez
depende la GPU"*: la línea de GPU aparece y desaparece según el gobernador arma o
desarma, y el promedio del HUD es sobre 120 frames, así que sobrevive ~2 s después
de desarmar. No era el hardware.

`gpu_timing::SceneTiming` separa los tres hechos —`Unsupported`, `NotRequested`,
`Pending`— y el HUD imprime `N/A (driver unsupported)`, `N/A (not measured)` o
`N/A (measuring)`. Nunca inventa un número.

### H2 — la nitidez que el visor no podía recuperar

La banda muerta es 13.0–17.33 ms, o sea **57.7 a 76.9 fps**. El disparo de subida
era `mean < 13.0 ms`, así que cualquier visor que aterrizara entre 60 y 77 fps
quedaba **congelado para siempre**: tenía margen real contra el objetivo de
60 fps pero no el suficiente para el disparo viejo. La captura 2 es exactamente
ese caso: 71.3 fps, 53 % de escala, **2.65 ms (16 %) del presupuesto sin usar**,
1.02 ms por encima del disparo.

Una tercera rama cubre esa ventana. Usa los mismos dos puntos medidos y los dos
ajustes afines de I6, pero apunta al 95 % del objetivo y se queda con el **menor**
número de píxeles de las dos respuestas (espejo de la regla de bajada). El punto
de mira queda **por debajo** de donde aterriza una bajada (`RES_TARGET_MS`), así
que las dos direcciones no pueden perseguirse.

Replay de la captura 2 (`target/sim_h2.py`):

| | Antes | Con H2 |
|---|---|---|
| Escala | 53.0 %, quieto para siempre | **62.0 %** |
| Píxeles | 302 637 | **413 505 (+36.6 %)** |
| Frame | 14.02 ms (71.3 fps) | 16.54 ms (**60.4 fps**) |
| Movimientos | 0 | 3 en ~10 s, después se queda quieto |

Sigue siendo general: no mira el contenido, sólo el costo medido.

### H5 — los tirones al cambiar de tab del header

**I6 no era la causa.** Se simuló la secuencia completa de un cambio de tab
(`target/sim_tabs.py`: el chase de altura marca `ui_anim`, `hold_size` fija el
target mientras viaja, la primera frame en calma hace el snap) con tres juegos de
alturas y comparando pre-I6 contra I6: **cero pasos del gobernador en los dos**, y
el único movimiento es de ≤2 % por `apply_budget` (I5). La hipótesis de que I6 lo
había amplificado quedó **refutada**.

Lo que sí aparece, igual en las dos versiones: **una reasignación del render
target por cada cambio de tab**. Cada tab tiene una altura natural distinta (el
doc de `layout_fx.rs` lo dice explícitamente), así que el rect del visor cambia, y
`ensure_target` recrea todas las texturas de escena y bind groups **si el tamaño
difiere aunque sea en un píxel**. `hold_size` evita la reasignación *durante* el
chase, pero la primera frame en calma la paga igual.

**H5** cuantiza la altura del **chrome** a una grilla de 16 points, redondeando
para arriba. Dos tabs cuyas filas difieren en pocos points piden la misma altura
de barra → el visor no se redimensiona → no hay reasignación. Cuesta como máximo
15 points de barra extra y **no remuestrea la imagen 3D**: el target se sigue
renderizando al tamaño exacto de su rect.

Es una mitigación, no una eliminación: dos tabs que caigan en grillas distintas
todavía pagan un snap. Para saber cuánto queda hay que capturar con el profiler
mientras se cambian de tabs — el scope `ribbon` y `Cat::Ui` ya están instrumentados
desde E1.

### Lo que no se hizo, y por qué

- **A5** (batches de GUI por frame) sigue pendiente, pero el punto del audit está
  partly viejo: la teselación ya está memoizada (`self.memo`, `self.cache`,
  `text_fit`, `surface_view.project_all`). Lo que se repite cada frame es la
  proyección y el `push` a `world_batches`. Para saltarlo hay que partir
  `Gui::draw` (~2200 líneas) en *interacción/layout* y *emisión de geometría*,
  porque hoy también llena `hits` y `vf_live`: saltarla entera rompería el input
  de las GUIs. Va en su propio PR, con pruebas, no improvisado acá.
- **Los +190 MB de RAM** al abrir los paneles están sin diagnosticar. Es una
  observación, no una causa; cae en C (UI) y hay que medirlo antes de tocar nada.

### Verificación

- `quality::tests::ramp`: **8 pruebas nuevas de H2** (más las 13 de I6), con
  curvas de costo, no tiempos constantes.
- `perf_overlay::`: 2 pruebas de H1 (las tres etiquetas son distintas, un número
  real siempre gana, un `NaN` no es un número).
- `layout_fx::`: 2 pruebas de H5 más la existente actualizada a la grilla.
- Simuladores: `target/sim_h2.py` **22/22**, `target/sim_regress.py` **68/68**
  (las aserciones de calidad preexistentes siguen valiendo), y 14/14 de las
  aserciones nuevas exactas de H2.
- Paso de CI nuevo: *Perf HUD & chrome height unit tests*, con la guarda de
  "0 passed" en los dos filtros.
- Contador nuevo: `3D resolution up-solves`. En el estado de la captura 2 debe
  leer ≥1; si lee 0, H2 no está disparando.

---

## 10. C — los +190 MB no eran los paneles: eran texturas especulativas del atlas

### La medición que faltaba

Las capturas post-I6 del mapa de grass (Adreno 619, Vulkan):

| | sin paneles | Explorer + Properties abiertos |
|---|---|---|
| FPS / 1 % low | 59.9 / 52.0 | 71.3 / 54.8 |
| Frame / CPU | 16.68 / 6.56 ms | 14.02 / 6.55 ms |
| 3D Scale | 50 % (1127×340) | 53 % (843×359) |
| **RAM** | **368.7 MB** | **558.7 MB (+190)** |

La hipótesis inicial eran los paneles (snapshots retenidos, caché de Properties,
`exit_fx` clonando shapes). La aritmética del atlas la descartó:

- `FontsImpl::new` arranca en `max_texture_side.at_most(16384)` × la altura para
  8 M téxeles ⇒ **8192×1024 o 16384×512 = 8 M téxeles = 32 MB en CPU + 32 MB en
  GPU desde el primer frame**, en cualquier teléfono.
- `gui_input::cache_check` llamaba a `prewarm_once` para el tamaño actual **y**
  para el doble, sin condición. El pool de egui-wgpu retiene las tres claves:

  | clave | tamaño | bytes |
  |---|---|---|
  | `mip_copy` actual | 8192×1024 + mips | 42.7 MB |
  | `font_atlas` doble | 8192×2048 | 64.0 MB |
  | `mip_copy` doble | 8192×2048 + mips | 85.3 MB |
  | **total** | | **192.0 MB** |

  Idéntico a 16384 de ancho. **192 MB ≈ los +190 observados.** Un lugar que
  nunca duplica el atlas (lo normal en un teléfono) los retenía igual, siempre.

### C3 — prewarm adaptativo (aplicado)

`mech::ATLAS_PREWARM_FILL = 0.55`. El prewarm del **siguiente** doble sólo se
prepara cuando el atlas está ≥ 55 % lleno, sigue siendo cuadrable
(`h < w`) y cabe bajo `MAX_PREWARM_TEXELS`. El `mip_copy` del tamaño actual se
sigue preparando siempre. `drop_except` también se dispara en la transición
(`Gui.prewarm_next`), así que el pool especulativo se **suelta**, no sólo se deja
de crear.

- Lugar que no duplica: **−149.3 MB** de pool, toda la sesión.
- Lugar que sí llena el atlas: el prewarm ocurre **antes** del desborde ⇒ no se
  introduce el tirón que el prewarm existía para evitar.
- `prewarm::key_bytes/pool_bytes/pool_len` exponen el coste; el HUD/profiler y el
  Dev Log lo muestran. La transición se registra en el Dev Log (área Memory).

Verificado con `tools/sim_c3.py` (15/15): ambos anchos, atlas vacío, atlas al
80 %, después de un doble real, y pasado el tope de téxeles.

### C1 — `exit_fx` clonaba el paint cada frame (aplicado)

`exit_fx::tick` clonaba los shapes de cada capa Foreground **todos los frames**
para poder mostrarla cuando desapareciera. Ahora `Seen` guarda una huella por
capa: si el paint no cambió, se **reutiliza el `Vec` anterior** (moviéndolo, no
clonándolo). La huella cubre rect de recorte, geometría, colores, `blur_width`,
`angle`, `brush`, y la identidad `Arc` de galleys y meshes. Devuelve `None` para
`Shape::Callback`, `ColorMode::UV` y brushes con textura ⇒ esas capas siguen
clonando (no se puede probar igualdad).

La captura **quita entrada por entrada** lo que sigue visible (`seen.remove`),
en vez de vaciar `seen` de golpe: lo que queda es exactamente lo que desapareció,
que es lo que alimenta el fade. Vaciarlo primero dejaba el diff sin nada que
comparar y **mataba todas las animaciones de salida en silencio** — por eso el
diff es una función pura (`closed_shapes`) con tests que fijan ese contrato.
9 tests nuevos en `exit_fx::tests`: 4 de la huella y 5 del contrato
captura/diff (capa que sigue, capa que se va, drenaje parcial, capa `handled`,
y que el `Vec` se mueva y no se clone).

### Dev Log — la medición, en el teléfono (opcional, pedido)

`Settings → Dev Log` (`src/dev_log_panel.rs`, `rustudio_core::dev_log`):

- **Console**: anillo acotado (4000 entradas / 512 KiB), niveles y áreas
  (`Ui`, `Render`, `Memory`, `Luau`, `Network`, `Assets`, `Input`, `App`),
  búsqueda, pausa, limpiar. **Tocar una línea la copia**; «Copy visible».
- **Memory**: RSS y el desglose por sección — atlas CPU/GPU, **pool de prewarm**,
  targets 3D (bytes exactos por textura, `render::target_bytes`), snapshots de
  paneles (`panel_cache::snapshot_bytes`), Output log, buffer del Dev Log — con
  una fila explícita **Unattributed** para el resto del proceso. Nunca se
  presenta una estimación como medida.
- **Timings**: `bench::totals()` acumulado por sección, ordenado.
- **Device**: GPU/driver/backend, `max_texture_dimension_2d`, atlas, plataforma.
- **Copy full report** y **Share report** (Android, `android::share::share_bytes`).

El feed corre cada 250 ms siempre (no sólo con el profiler), así que el historial
ya está cuando algo falla. Las mismas filas de memoria van al `.rsprof`
(`profiler_counters`), para diagnosticar sin abrir el panel.

### C2 — pendiente de medir

`ui_floating_body` (dibujo directo, `mobile_windows.rs:1566`) vs `panel_capture`
+ `panel_replay` (snapshot, `panel_cache.rs:192`/`:166`) para paneles flotantes:
hay que medir antes de cambiar. **La medición ya está en el teléfono**: las tres
secciones existen en `bench`, así que `Settings → Dev Log → Timings` las muestra
en ms acumulados, ordenadas, con «Copy timings»; y `Memory → Panel snapshots`
(`panel_cache::snapshot_bytes`) da los bytes retenidos, que es el otro dato que
faltaba. La pestaña Timings nombra el par a comparar. Con esas dos cifras se
decide si vale la pena dibujar el cuerpo flotante directamente.

## 11. El instrumento estaba roto en Android — y C2 resultó ya estar hecho

### Lo que confirmó el teléfono (Adreno 619, Vulkan, release)

| | predicho | medido |
|---|---|---|
| `max_texture_dimension_2d` | 8192 | **8192** |
| Font atlas | 8192×1024 | **8192×1024** |
| **Atlas prewarm pool** | 42.7 MB (antes 192.0) | **42.7 MB** |
| Panel snapshots | ~0 B | **0.0 MB** |
| 3D render targets | — | 8.3 MB |

**C3 confirmado: −149.3 MB.** Y el usuario confirmó que los tirones al cambiar de
tab desaparecieron (H5).

### C2 cerrado: ya estaba hecho

```rust
// src/app.rs
Tab::Explorer if self.window.is_none() => self.ed.docked_panel(ui, *tab, Editor::explorer_ui),
Tab::Explorer                            => self.ed.explorer_ui(ui),
```

`window.is_some()` = ventana flotante ⇒ **dibujo directo**, sin snapshot. El
capture/replay es sólo para paneles **acoplados**, y `mobile_floating_windows`
está on por defecto en Android. `Panel snapshots 0.0 MB` lo confirma en el
dispositivo: el cache ni siquiera está en el camino. La hipótesis de C2 estaba
mal planteada; no hay nada que cambiar.

### Fallo 1 — Android no es `target_os = "linux"`

`platform::resident_bytes()` y `platform::low_memory()` estaban bajo
`#[cfg(target_os = "linux")]`. En Android `target_os` es **`"android"`**, así que
caían al ramal `None` / `false`. El propio crate lo sabe en `load_average`
(`all(unix, not(target_os = "android"))`). Consecuencias, todas silenciosas:

- Dev Log: **RSS 0.0 MB**, y *Unattributed* 0 por arrastre.
- `Stats.GetTotalMemoryUsageMb()` → **0 a los scripts Luau**.
- El contador de RSS del profiler → el `.rsprof` salía con RSS 0.
- `replicate_streaming.rs` → **la guardia por memoria baja nunca se activaba**.

Arreglo: `any(target_os = "linux", target_os = "android")` en ambos ramales, el
resto de las plataformas excluido en el fallback, page size con respaldo 4096 si
`sysconf` responde 0 (Bionic), y el parseo extraído a `parse_statm_rss` con tests.
Más `platform::set_low_memory_hint` / `low_memory_hint`: Android manda su propia
señal (`onTrimMemory` / `onLowMemory`, y `MemoryInfo.low`), que es autoritativa
porque `lmkd` mata bastante antes de que `MemAvailable` parezca escaso. Se
engancha en `android/memory.rs`, y se refresca una vez por segundo para que la
presión **también pueda bajar** (`onTrimMemory` sólo informa subidas).

### Fallo 2 — Timings vacío

`bench::scope` sólo acumula dentro de una ventana `--bench` o con
`RUSTUDIO_BENCH_TOTALS=1`. En una corrida normal del teléfono no se registraba
nada. Ahora `bench::set_sections_forced` lo pide el Dev Log **mientras su página
está abierta**, y se apaga solo al cerrarla (el feed de 250 ms corre siempre).
Cerrado cuesta una carga atómica relajada y ninguna lectura de reloj: el que no
está midiendo no paga nada. `totals_with_calls` añade el conteo, y la pestaña
muestra **ms/call** junto al total — «lento una vez» y «barato, cada frame» son
problemas distintos.

### Fallo 3 — Console vacío

Nada escribía al ring salvo los eventos del atlas, y el atlas no creció ni cambió
de estado. Ahora hay ganchos en los puntos por los que ya pasa todo:

| qué | dónde |
|---|---|
| Abrir place / proyecto (nombre + instancias) | `src/app.rs` |
| Cambiar de tab de place | `src/app.rs` |
| Abrir / cerrar panel (docked y flotante) | `src/app.rs`, el único choke point |
| Play / Stop | `rustudio-player/src/play.rs` |
| **Todo warning y error del Output** | `Game::push_log` + `append_play_output` |
| `onTrimMemory` / memoria baja / pasos de RSS | `src/android/memory.rs` |
| Crecimiento del atlas y prewarm on/off | `gui_input.rs` (§10) |

Info queda fuera: el Output recibe trazas por frame y sepultaría el resto.

**Repeticiones se pliegan.** Un script que falla cada frame llenaba el anillo en
un segundo y borraba justamente los eventos que lo explican. Ahora una línea
igual consecutiva incrementa `repeats` y se muestra `(x500)`, sin desalojar nada.

### Fallo 4 — dos filas sin medir, ahora medidas

- **Meshes**: `MeshPool::bytes()` suma los slabs de vértices e índices más las
  subidas pendientes. Los slabs se asignan enteros (8 + 4 MB en Android), así que
  es lo que el driver entregó, no lo que los meshes de dentro usan.
- **Luau heaps**: `Game::lua_heap_bytes()` (server + client). La nota dice que es
  0 mientras no se está jugando, en vez de dejarlo parecer un fallo.

## Orden recomendado

1. ~~**Bug de ventanas flotantes** (§1)~~ — **hecho**, mergeado en el PR #12.
2. ~~**E1 (medición)**~~ — **hecho**, mergeado en el PR #12 (§3).
3. ~~**G2 (resolución adaptativa)**~~ — **hecho**, mergeado en el PR #13 (§4).
4. ~~**H2 + G3 + G4**~~ — **hecho**, mergeado en el PR #14 (§5): suelo por
   dispositivo, perfil a 60 fps, SunRays por tier. Más el APK único de arm64.
5. ~~**I1–I5**~~ — **hecho** en esta rama (§6): la regresión de las animaciones,
   resolución primero / detalle después, y el presupuesto de píxeles aprendido.
6. ~~**G5 + A1–A4**~~ — **hecho** en esta rama (§7): la rejilla se construye para
   la cámara, y el trabajo por frame que nadie lee ya no se hace.
7. ~~**I6 (la rampa)**~~ — **hecho** en esta rama (§8): la escala se resuelve con
   dos mediciones en vez de buscarse en ocho pasos de 8 %.
8. ~~**H1 + H2 + H5**~~ — **hecho** en esta rama (§9): el HUD deja de mentir, el
   visor recupera la nitidez que regalaba entre 60 y 77 fps, y la grilla del
   chrome quita la reasignación por cambio de tab.
9. **A5** — batches de GUI por frame. Requiere partir `Gui::draw` en interacción
   y emisión de geometría (ver §9).
10. **C1 + C3 + Dev Log** — **hecho**, mergeado en el PR #19 (§10): los +190 MB eran
    texturas especulativas del atlas, no los paneles; el prewarm ahora es
    adaptativo (−149 MB en un lugar que no duplica el atlas), `exit_fx` deja de
    clonar el paint cada frame, y `Settings → Dev Log` muestra consola, memoria,
    tiempos y dispositivo con botones de copiar, en el teléfono.
10b. **C2 + el instrumento** — **hecho** en esta rama (§11): C2 resultó ya estar
    implementado (los paneles flotantes dibujan directo), y el reporte del
    teléfono destapó que Android no es `target_os = "linux"` (RSS 0, guardia de
    streaming muerta), que Timings no acumulaba fuera de `--bench`, y que la
    Console no tenía ganchos. Los cuatro arreglados.
11. **B1–B3** — escenas grandes (alta ganancia, requiere más cuidado).
12. **D1–D2** — Luau (verificación).
13. **F** — 32-bit: `docs/ANDROID-32BIT.md` §0 dice qué dispositivos quedan
    afuera (Android Go de 32 bits y hardware pre-2016) y por qué va después.

G va primero porque la medición del usuario muestra que el cuello de botella es
por píxel: A–D atacan trabajo por frame y por instancia, que no explican la
caída de 120 a 50 fps al minimizar los paneles.

Cada paso se entrega como PR independiente con sus tests y verificación de CI,
sin pérdida de calidad de preview, como siempre.

---

## 12. Las caídas al cambiar de pestaña (esta rama)

El reporte del teléfono después de #20 (Flat Place, Adreno 619, 413.5 MB RSS)
trajo cuatro cosas distintas. Esta rama las trata por separado, un commit por
tema.

### 12.1 La caída al animar la cabecera

**No faltaba el hold: llegaba un frame tarde.** `game_view.rs` ya sostenía
`last_render_target` mientras la cabecera animaba, pero leía sólo el slot
`rforge_ui_anim_current` — el frame *anterior*. Los paneles de la cinta dibujan
antes del viewport, así que en el primer frame del chase `next` ya está marcado
y `current` todavía no: ese frame renderizaba a un tamaño intermedio y
`ensure_target` rehacía **todas** las texturas de escena y sus bind groups
(~12.7 MB en el teléfono). Ahora se leen los dos slots (`ui_anim_now`), y el
hold empieza en el primer frame que se mueve.

**Y el hold sólo cubría lo que el viewport sabía que animaba.** Un resize por
teclado, rotación o arrastre de ventana seguía reconstruyendo por frame. La
decisión pasó al renderer (`settled_size`):

- mientras el cromo anima, sostiene el tamaño sin importar cuánto dure;
- si no, espera `RESIZE_SETTLE_FRAMES` (3) frames tranquilos **al mismo tamaño**
  antes de reconstruir una vez;
- un cambio de área mayor a `RESIZE_MAX_AREA_RATIO` (2×) o un cambio de MSAA
  reconstruye en el acto: una rotación nunca se estira.

La animación se conserva; la imagen se estira sub-píxel ~0.27 s y calza exacta
al asentar. `ensure_target` ahora mide y cuenta cada reconstrucción
(`r_target_rebuild`, `count: target rebuilds`), así que el próximo reporte dice
cuántas hubo en vez de dejarlo a inferencia. `last_render_target` informa lo que
se dibujó, no lo que se pidió.

Nota de lectura del reporte: **`dock_panels` (3.633 ms) contiene `viewport`
(3.416 ms)** — no es un costo independiente. Sumar ambos duplicaba el viewport.

### 12.2 Dos mentiras del Dev Log

- **`count: quality level` no son milisegundos.** Es `bench::add(nombre, valor,
  1)`: una lectura por frame. Mostrar la suma como «4452.0 ms» inventaba un costo
  de cuatro segundos. Los contadores van en su propio bloque, con su lectura
  media (`quality level  1.00 avg  x4452`), y `bench::format_total` arma la fila
  para la pantalla, el botón *Copy timings* y el reporte completo — los tres
  tienen que decir lo mismo.
- **`onTrimMemory level 20` es `UI_HIDDEN`, no presión de memoria.** El 20 se
  manda cuando la UI deja de verse (app al fondo, teclado, panel de
  notificaciones) y el 40 es `BACKGROUND`; ninguno dice nada sobre memoria
  libre. El teléfono los registró a 188 MB y 411 MB con 2825 MB disponibles y un
  umbral de 216 MB. Sin embargo ambos enganchaban `LOW_MEMORY`, que arma el
  back-off de streaming. Peor: `log_trim` llamaba `take_low_memory()` en nivel
  ≥ 20 y **tiraba la respuesta**, tragándose un aviso real que llegara junto al
  `UI_HIDDEN`; y la relectura de `MemoryInfo.low` sólo corría cuando el RSS
  cruzaba un escalón de 256 MB, así que el flag quedaba armado minutos después
  de pasada la presión. Ahora sólo engancha nivel ≥ 60 (o `MemoryInfo.low` en
  vivo), el aviso queda para `tick`, y la lectura viva se toma en **cada** vuelta
  del cadencia de un segundo que ya existía. Los avisos de ciclo de vida se
  registran como eventos, no como warnings, y se nombran.

### 12.3 Los 294.1 MB sin atribuir

El contador de píxeles sueltos sólo ve los píxeles decodificados **antes** de
subirlos; una vez subida la textura y liberada su copia en RAM, contaba cero.
El pool más grande de un lugar texturado era invisible. Cinco pools que no se
contaban en absoluto:

| Fila nueva | Qué cuenta |
| --- | --- |
| `Part textures (GPU)` | texturas subidas con sus mips, mapas de SurfaceAppearance y máscaras emisivas |
| `Material arrays (GPU)` | los arrays de albedo, surface y emission de Studio, cada capa y mip |
| `Material packs (CPU)` | previews de color y constantes retenidas en RAM |
| `Terrain & grass (GPU)` | buffers de vértices de terreno y pasto, incluido el pool reciclado |
| `Instances (GPU)` | buffers de instancias por frame y estáticas |

Los arrays de material reusan `texture_bytes` en vez de repetir la aritmética,
y ese helper tenía `Rg8Unorm` a 4 B/px: el array de emission es de 2, así que se
sobrestimaba en la mitad otra vez. Arreglado, con test.

### 12.4 Trabajo por frame que no hacía nada

- **`gpu_timing_end_frame` (0.436 ms/frame)** resolvía queries, hacía
  `device.poll` y recorría el anillo de read-back incluso cuando el frame no
  escribió ningún timestamp. Y **cada frame que reusa la textura cacheada no
  escribe ninguno**: durante la animación de la cabecera esto era overhead puro
  justo en los frames que ya venían apretados. Ahora se rastrea si se escribió un
  timestamp y cuántos read-backs están pendientes; con ambos vacíos vuelve antes
  del mutex. `last`/`encoder_start` ya están en `None` en ese estado, así que
  saltearlo es equivalente, no aproximado.
- **`plugin_tick` (0.435 ms/frame)** tomaba un lock de escritura sobre el global
  de estado del editor que leen los hilos de plugins, cada tick, para guardar
  valores que sólo cambian cuando el usuario toca la barra. Ahora sólo cuando
  difieren.

Ninguno de los dos pierde calidad: se saltea trabajo cuyo resultado nadie lee.
