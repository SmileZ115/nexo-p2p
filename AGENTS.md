# AGENTS.md — Guia de Engenharia do Janjinha (`nexo-p2p`)

Este arquivo documenta a arquitetura real, invariantes críticos, armadilhas já resolvidas e convenções de build/release do projeto **Janjinha** (`nexo-p2p`).

---

## 1. Arquitetura Atual

- **Transporte de Mídia:** **MoQ (Media over QUIC)** sobre **Iroh QUIC** (`src/moq.rs`), com hole-punching direto e fallback automático via relay HTTPS/WebSocket. **WebRTC (`gst-webrtc`, `gst-sdp`, ICE, STUN, TURN, RTP) foi completamente removido.**
- **Priorização e Resiliência MoQ:**
  - `AUDIO_PRIORITY = 100` > `VIDEO_PRIORITY = 10` (streams QUIC unidirecionais separados; áudio nunca espera pelo vídeo).
  - Vídeo envia 1 stream QUIC por GOP (`group_id`). Em congestão severa (`rx.len() > 30`), descarta deltas atrasados e solicita keyframe.
  - `RequestKeyframe` imediato no canal de controle (`i32::MAX`) com backoff exponencial no receptor (`300ms → 2400ms`), guarda `< 1s` desde o último keyframe recebido, e cooldown de `300ms` no transmissor.
- **Controle de Congestionamento (PCC) e Escada 16:9 (`src/quality.rs`):**
  - Alvo padrão `1080p60` (`PRESETS[0]`), ajustado por função de utilidade (`adjust_pcc`) usando taxa entregue, gradiente de RTT e `dropped_groups`.
  - **Histerese (10s):** após queda de bitrate (ou após cada subida), aguarda `>= 10s` com `loss == 0%` e `encoded_fps >= target_fps` antes de tentar subir 1 único degrau.
  - **Recuperação em degraus (`Bitrate → FPS → Resolução`):** sobe o bitrate em incrementos graduais (`+200..500 kb/s`) até o teto do degrau atual e só promove FPS/resolução quando o bitrate atinge o teto daquele degrau com encoder saudável.
  - **Trava de CPU:** se `encoded_fps < target_fps`, o PCC congela o bitrate atual (não sobe nem desce) e zera a janela de histerese até a CPU respirar.
  - **Escada fixa 16:9** (nunca usa resoluções quebradas por percentual e nunca cai abaixo de `30 fps`):
    `1920×1080@60` → `1920×1080@30` → `1280×720@60` → `1280×720@30` → `960×540@30` → `640×360@30` → `480×270@30`.
- **Captura e Decodificação GStreamer (`src/media.rs`, `src/viewer.rs`):**
  - **Windows:** `d3d11screencapturesrc` + `amfh264enc` / `mfh264enc` (com `bitrate` e `max-bitrate` dinâmicos) + `d3d11h264dec`.
  - **Linux:** `pipewiresrc` (Wayland) / `ximagesrc` (X11) + `vah264enc` (se disponível) → `openh264enc` → `vp8enc`; decodificação `avdec_h264` → `openh264dec` / `vp8dec`.
  - **Áudio:** Opus `48 kHz` estéreo (`10–20 ms`), `opusparse ! opusdec` (com fallback caso `opusparse` falte em ambiente dev).
- **Salas e Diretório Descentralizado (`src/room.rs`, `src/nostr.rs`, `src/directory.rs`):**
  - Salas P2P sobre Iroh com reconexão automática (`MAX_RECONNECT_ATTEMPTS = 20`, teto `30s` + jitter `0..1500 ms`) e timeouts adaptativos por estágio (`5s` LAN / `15s` relay Internet / `6s` handshake).
  - Descoberta via eventos **Nostr** (`kind 30078` NIP-78, Schnorr `k256`), separando `WRITE_RELAYS` (`damus`, `nos.lol`, `offchain.pub`, `nostr.mom`) de `READ_RELAYS` (inclui `relay.primal.net`), com timeout de `5s` e backoff por relay (`5s → 120s`).
- **Diagnósticos (`src/diagnostics.rs`):** logs em texto `.log` + sidecar estruturado `.jsonl` (`[app]`, `[moq]`, `[pcc]`, `[vídeo]`, `[mídia]`, `[sala]`, `[nostr_publish]`, `[perfil]`). `GST_DEBUG` configurável via `JANJINHA_GST_DEBUG` ou `GST_DEBUG`.

---

## 2. Mapa de Módulos

- `src/main.rs` — entrypoint, CLI (`--lan`, `--test-pattern`, `--no-browser`, `--moq-bench-pub`, `--moq-bench-sub`), servidor HTTP local.
- `src/moq.rs` — `Publisher`, `SubscriberState`, `spawn_subscriber`, `PeerTelemetry`, benchmark loopback (`in_process_moq_loopback_baseline`).
- `src/media.rs` — pipeline GStreamer de captura/encode, `Codec::set_bitrate` (`bitrate` + `max-bitrate`), `is_video_keyframe`, `Broadcast::monitor`.
- `src/viewer.rs` — pipeline GStreamer de reprodução (`build_playback_branches`, `VideoOutput::resize`), `Viewer::drop`.
- `src/quality.rs` — `Adaptive::adjust_pcc`, `PROFILE_STEPS`, `smaller_profile`, `measure_upload`.
- `src/metrics.rs` — `Metrics` (FPS captura/encode, `frames_dropados`, nível de áudio).
- `src/room.rs` — salas Iroh, `dial()` adaptativo, `invite_link()`.
- `src/nostr.rs` & `src/directory.rs` — eventos NIP-78, `WRITE_RELAYS`/`READ_RELAYS`, fallback com backoff.
- `src/desktop/` — interface `egui`: `rooms.rs` (reconexão), `watch.rs` (grade e menu local), `friends.rs` (chat/arquivos P2P, seletor de pasta e `GB`/`MB`/`MB/s`), `avatar.rs` (processamento e `decode`), `profile_ui.rs` (efeitos Neon/Gummy/Prismático).
- `packaging/linux/stage.py` & `packaging/windows/stage.py` — lista de plugins GStreamer empacotados no AppImage e instalador Windows.

---

## 3. Invariantes Críticos (NÃO regredir)

1. **Keyframes H.264 (`src/media.rs`):** `h264parse config-interval=-1` marca buffers IDR com `GST_BUFFER_FLAG_HEADER` (porque SPS+PPS vão no mesmo Access Unit). **Nunca** filtrar `BufferFlags::HEADER` ao detectar keyframes — usar `is_video_keyframe` (`size() > 0 && !flags.contains(DELTA_UNIT)`).
2. **Caps no `appsrc` (`src/viewer.rs`):** sempre chamar `video_src.set_caps(...)` e `audio_src.set_caps(...)` com caps fixas (`width`, `height`, `framerate`, `stream-format`, `alignment` / `rate`, `channels`) e **nunca** colocar `capsfilter` anônimo após `appsrc` sem caps (causa `Filter caps do not completely specify the output format` no GStreamer 1.22).
3. **`VideoOutput::resize` (`src/viewer.rs`):** manter `.field("height", gst::IntRange::new(1, 2160))` no `capsfilter` `video_size` junto com `width` e `format=RGBA`.
4. **Encerramento do `SubscriberState` (`src/viewer.rs` / `src/moq.rs`):** `spawn_subscriber` mantém `Arc<SubscriberState>` na task Tokio; **sempre** chamar `self.subscriber.stop()` em `Viewer::drop()` para evitar receptores zumbis.
5. **Sobreposição de GOPs e threshold de buffer (`src/moq.rs`):** só contar `dropped_groups` e pedir keyframe quando `latest > group_id + 1` (1 GOP de sobreposição QUIC é normal). Manter `BUFFER_KEYFRAME_THRESHOLD_MS >= 450` (acima dos `225 ms` normais da Internet) e `GOP_WRITE_TIMEOUT >= 2500 ms`.
6. **`Publisher::start` em contexto async (`src/moq.rs`):** `Publisher::start` chama `runtime()?.block_on(...)` internamente; ao chamá-lo de `async fn` / `#[tokio::test]`, envolver em `tokio::task::spawn_blocking(...)`.
7. **Assinatura Nostr NIP-01 (`src/nostr.rs`):** usar `sign_raw` / `verify_raw` diretamente sobre `id_bytes` (32 bytes). Nunca usar `sign` / `verify` (que aplicam SHA-256 extra e fazem todo relay rejeitar com `invalid: bad signature`).
8. **Avatar `decode` (`src/desktop/avatar.rs`):** manter limite de `decode()` em `FULL_AVATAR_BYTES.max(ASSET_BYTES)` (`100 KiB`), alinhado ao limite de compressão de `ImageKind::Avatar`.
9. **Empacotamento (`packaging/*/stage.py`):** manter `"opusparse"` na lista `PLUGINS` e não reintroduzir plugins WebRTC/ICE/RTP (`webrtc`, `nice`, `dtls`, `sctp`, `srtp`, `rtp`, `rtpmanager`).

---

## 4. Convenções de Build, Testes e Release

- **Versionamento:** a cada atualização funcional, incrementar `version` em `Cargo.toml`, atualizar `Cargo.lock` (`cargo test` / `cargo check`), adicionar seção no `CHANGELOG.md` e criar uma **nova tag** (`v0.22.x`). Nunca sobrescrever tags antigas após publicadas.
- **Git Push:** **nunca** executar `git push` diretamente (a chave SSH exige passphrase); sempre informar ao usuário o comando exato (`git push origin main && git push origin v0.22.x`).
- **Testes principais:**
  - `cargo test --locked quality::` — PCC, recuperação rápida e escada 16:9.
  - `cargo test --locked moq::` — loopback MoQ in-process (`JANJINHA_LOOPBACK_SECS=300` para soak de 5 min).
  - `cargo test --locked h264parse_keyframes_flow_through_moq` — H.264 real (`h264parse`) sobre MoQ.
  - `cargo test --locked h264_appsrc_negotiates_without_capsfilter_error` — negociação `appsrc` H.264.
  - `cargo test --locked friends::` — formatação `GB`/`MB`/`MB/s`.
  - `cargo test --locked avatar::` — avatares GIF/PNG/WebP até `100 KiB`.
  - `cargo test --locked nostr::` e `directory::` — NIP-78/Schnorr (`nostr_relays_accept_kind_30078_writes -- --ignored --nocapture` testa escrita ao vivo nos relays).
  - Teste B (dois processos): `./janjinha --lan --moq-bench-pub` e `./janjinha --lan --moq-bench-sub "<offer>"`.
