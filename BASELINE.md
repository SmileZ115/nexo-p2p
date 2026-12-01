# Baseline de Performance — MoQ sobre Iroh QUIC

## 1. Loopback in-process (camada MoQ pura — `moq::tests::in_process_moq_loopback_baseline`)
- **Commit / Tag**: `v0.22.0`
- **Ambiente**: Linux x86_64 (loopback local, `cargo test --locked`)
- **Run 5s (300 frames vídeo / 250 frames áudio @ 60 fps)**:
  - `connect_ms`: `29.17 ms`
  - `video_frames`: `300/300` (`60.0 fps`)
  - `audio_frames`: `250/250`
  - `rtt_ms`: `3.47 ms`
  - `cpu_pct`: `8.8%`
  - **Latência por frame**: `p50 = 1 ms`, `p99 = 1 ms`, `max = 1 ms`
  - **Histograma (`<5`, `5..15`, `15..50`, `50..150`, `>=150` ms)**: `[300, 0, 0, 0, 0]`
  - **Checkpoints (`frame 1, 100, 1000, 10000`)**: `(1ms? / 0 ms, 1 ms, -, -)` (`Some(0), Some(1), None, None`)

Comando para soak de 5 minutos (300s) verificando acúmulo de buffer / drift nos checkpoints 1, 100, 1000 e 10000:
```bash
JANJINHA_LOOPBACK_SECS=300 cargo test --locked in_process_moq_loopback_baseline -- --nocapture
```

## 2. Teste A — Pipeline GStreamer real + MoQ in-process (`viewer::tests::gstreamer_moq_in_process_pipeline`)
Mede `first_frame_ms`, `frames` decodificados e `fps` real passando por encoder/decoder GStreamer + MoQ no mesmo processo.
*(No host Linux atual `vp8enc` não está instalado; executar em Windows ou ambiente com GStreamer completo).*

- Sintético (`videotestsrc`):
```bash
JANJINHA_LOOPBACK_SECS=10 cargo test --locked gstreamer_moq_in_process_pipeline -- --nocapture
```
- Captura real de tela (`d3d11screencapturesrc` no Windows):
```bash
JANJINHA_TEST_REAL_CAPTURE=1 JANJINHA_LOOPBACK_SECS=10 cargo test --locked gstreamer_moq_in_process_pipeline -- --nocapture
```

## 3. Teste B — Dois processos na mesma máquina (`--moq-bench-pub` / `--moq-bench-sub`)
- **Run 5s (`--lan`, 150 frames vídeo / 249 áudio @ 30 fps, processos OS distintos)**:
  - `connect_ms`: `51.39 ms`
  - `first_frame_ms`: `191.74 ms`
  - `video_frames`: `150` (`30.0 fps`)
  - `audio_frames`: `249`
  - `rtt_ms`: `1.46 ms`
  - `cpu_ms` / `cpu_pct`: sub `181.87 ms` (`2.9%`) · pub `181.70 ms`
  - **Latência por frame (wall-clock entre processos)**: `p50 = 1.00 ms`, `p99 = 1.00 ms`, `max = 2.00 ms`
  - **Histograma (`<5`, `5..15`, `15..50`, `50..150`, `>=150` ms)**: `[150, 0, 0, 0, 0]`
  - **Checkpoints (`frame 1, 100, 1000, 10000`)**: `(2.0 ms, 1.0 ms, None, None)`

Como rodar em dois terminais (ex.: soak de 5 minutos com `JANJINHA_LOOPBACK_SECS=300`):
```bash
# Terminal 1 (Publisher) — imprime OFFER:<codigo>
JANJINHA_LOOPBACK_SECS=300 ./janjinha --lan --moq-bench-pub

# Terminal 2 (Subscriber)
JANJINHA_LOOPBACK_SECS=300 ./janjinha --lan --moq-bench-sub "<codigo>"
```
