# AGENTS.md — Guia de Engenharia do Janjinha (`nexo-p2p`)

Este arquivo documenta a arquitetura real, invariantes críticos, armadilhas já resolvidas e convenções de build/release do projeto **Janjinha** (`nexo-p2p`).

---

## 1. Arquitetura Atual

- **Transporte de Mídia:** **MoQ (Media over QUIC)** sobre **Iroh QUIC** (`src/moq.rs`), com hole-punching direto e fallback automático via relay HTTPS/WebSocket. **WebRTC (`gst-webrtc`, `gst-sdp`, ICE, STUN, TURN, RTP) foi completamente removido.**
- **Priorização e Resiliência MoQ:**
  - `AUDIO_PRIORITY = 100` > `VIDEO_PRIORITY = 10` (streams QUIC unidirecionais separados; áudio nunca espera pelo vídeo).
  - Vídeo envia 1 stream QUIC por GOP (`group_id`). Em congestão severa (`rx.len() > 30`), descarta deltas atrasados e solicita keyframe.
  - `RequestKeyframe` imediato no canal de controle (`i32::MAX`) com backoff exponencial no receptor (`300ms → 2400ms`), guarda `< 1s` desde o último keyframe recebido, e cooldown de `300ms` por espectador no transmissor.
  - **Ritmo global de keyframes (`KeyframePacer`, `janjinha-core` + `src/media.rs`):** todo pedido de keyframe de uma transmissão (entrada de espectador, `RequestKeyframe`, telemetria, congestão/timeout do sender, IDR periódico) passa por um único pacer: no máximo **1 IDR forçado por segundo**, quantos espectadores pedirem. Pedido durante o cooldown é adiado (um único timer), não descartado; um keyframe natural do GOP atende pedidos pendentes, mas só keyframes forçados contam para o intervalo (quem entra logo após um keyframe natural recebe o seu na hora).
  - **Créditos de stream QUIC (`src/moq.rs`):** `bind_endpoint` aceita `MAX_CONCURRENT_UNI_STREAMS = 512` streams unidirecionais (o padrão 100 esgotava em ~9 s com RTT de relay de 12 s, travando os senders em `open_uni` = 0 fps). `open_uni` sempre com timeout: vídeo `GOP_OPEN_TIMEOUT` (2,5 s) → GOP descartado como perdido + keyframe; áudio `AUDIO_WRITE_TIMEOUT` (250 ms) → grupo de 100 ms descartado.
- **Controle de Congestionamento (PCC) e Escada 16:9 (`src/quality.rs`):**
  - Alvo padrão `1080p60` (`PRESETS[2]`; `PRESETS[0]` é `720p30`), ajustado por função de utilidade (`adjust_pcc`) usando taxa entregue, gradiente de RTT e `dropped_groups`.
  - **Histerese (10s):** após queda de bitrate (ou após cada subida), aguarda `>= 10s` com `loss == 0%` e `encoded_fps >= target_fps` antes de tentar subir 1 único degrau.
  - **Recuperação em degraus (`FPS → Bitrate → Resolução`):** com o teto de `30 fps` ativo e a espera vencida, volta primeiro aos 60 fps; depois sobe o bitrate em incrementos graduais (`+200..500 kb/s`) até o teto do degrau atual e só promove a resolução quando o bitrate atinge o teto daquele degrau com encoder saudável.
  - **Perda por quadro, não só por grupo (`janjinha-core::delivery`, `src/moq.rs`):** numa rota mais lenta que o bitrate o espectador recebe o keyframe e o começo de cada GOP e o resto é cortado quando o GOP seguinte começa: nenhum grupo inteiro se perde e a perda por grupo fica em 0% com o espectador a 5–8 fps. Por isso a telemetria leva `newest_pts_ms` (pts do quadro de vídeo mais novo recebido) e o transmissor compara, por espectador (`FrameDelivery`), os quadros enviados até esse pts com os recebidos (quadros em trânsito não contam). `loss_frac` do espectador = `max(perda por grupo, perda por quadro)`.
  - **O pior espectador define o bitrate (`broadcast_loss`, `Broadcast::monitor`):** um único encoder serve todos, então a perda da transmissão é a **máxima** entre espectadores (a mediana com 2 espectadores escondia 85% de perda de um deles). O RTT continua pela mediana.
  - **Perda antes da trava de CPU:** perda (`>= 4%` → 76%; `>= 12%` → 62%) e congestão cortam o bitrate **mesmo com o encoder atrasado** (num PC rodando jogo ele fica atrasado quase o tempo todo).
  - **Trava de CPU:** sem perda, se `encoded_fps < target_fps`, o PCC congela o bitrate atual (não sobe) e zera a janela de histerese até a CPU respirar.
  - **Descida de degrau limita o bitrate:** ao descer de degrau (pelo encoder ou pela rede) o alvo fica no máximo no teto daquele degrau (`PROFILE_STEPS[step - 1].3`: `4500` em `720p60` … `700` em `270p60`), nunca `270p` a `6000 kb/s`.
  - **Recuo de sondagem (`ProbeBackoff`):** a primeira perda só espera a histerese normal; cada nova subida que volta a perder segura o bitrate no último valor sem perda por 1, 2, 4 e até 8 min (sem isso, rota estreita = gagueira a cada 20 s para sempre). Falhas esquecidas após 10 min sem perda; a espera acaba na hora quando o número de espectadores cai.
  - **Degrau só cai abaixo de 3/4 do limiar (`keeps_rung`):** um degrau é mantido até o alvo ficar abaixo de 3/4 do bitrate que o promove, então um único corte de 24% (inclusive a partir do slow-start de `4500`) não derruba FPS/resolução e um degrau recém-promovido não volta na hora (fim do ping-pong `270p ↔ 360p`).
  - **Encoder entre o piso e o alvo (ex.: 40–55 de 60 fps) por 10 s** desce 1 degrau (`1080p60 → 720p60`). Só contam quadros perdidos entre captura e encoder (`Signals::capture_fps`): fonte que entrega menos quadros (jogo a 45 fps, tela parada) não é encoder lento.
  - **Sem retentar degrau que o encoder não sustentou:** após descer por encoder (sufoco, abaixo do piso ou CPU crítica), não promove de volta àquele degrau por 2 min, dobrando a cada nova falha no mesmo degrau (2 → 4 → 8 → 16 min).
  - **Escada fixa 16:9, 60 fps primeiro** (nunca usa resoluções quebradas por percentual e nunca cai abaixo de `30 fps`):
    `1920×1080@60` → `1280×720@60` → `960×540@60` → `640×360@60` → `480×270@60` (promovem em `4500`, `2500`, `1400`, `700` kb/s). O bitrate mínimo (`420`) mantém `270p60`: **a rede nunca derruba o fps**, só a resolução.
  - **Teto de 30 fps só para encoder limitado por quadro (`Adaptive::encoder_gave_up`):** a 60 fps, encoder que não dá conta desce 1 resolução. Se no degrau menor ele faz menos de 1,5× os quadros do degrau anterior, o limite é por quadro (jogo segurando a GPU): volta à resolução maior com `fps_capped` (todos os degraus a `30 fps`) e tenta 60 fps de novo após 2 → 4 → 8 → 16 min. Com o teto ativo, falha do encoder só baixa a resolução. `Adaptive::profile(nominal)` dá resolução **e** fps; mudança só de fps também volta como `Adaptation`.
  - **Perfil inicial 60 fps (`Quality::initial`):** é também o teto da escada. `>= 72 fps` no benchmark de 1080p e `>= 4500 kb/s` de orçamento → `1080p60`; `>= 18 fps` → `720p60`; abaixo disso `360p30`.
- **Codecs H.265/AV1 e negociação por espectador (`janjinha-core::codec`, `src/media.rs`, `src/moq.rs`, `src/viewer.rs`):**
  - **Candidatos (`codec::candidates`, alimentado por `available_encoders`):** com GPU, `AV1 → H.265 → H.264` por hardware (os que `hardware_encoders` encontra: AMF e Media Foundation no Windows, VA-API no Linux) e `VP8` por software como último recurso; sem GPU, OpenH264 se instalado, senão VP8. A transmissão começa no primeiro que inicia.
  - **Cada espectador diz o que decodifica:** `Subscribe.decoders` (opcional) leva `viewer::decodable_formats` (formatos com decodificador disponível, o da GPU primeiro). `Broadcast::monitor` → `follow_viewers` entrega os formatos dos espectadores **conectados** a `CodecSwitch::decide`: troca na hora se alguém não decodifica o codec atual; volta ao mais eficiente só após `UPGRADE_DELAY` (10 s) com todos decodificando; codec cujo encoder falhou nunca mais é escolhido.
  - **Troca ao vivo (`swap_encoder`):** substitui tudo entre o capsfilter `main_size` e o tee `video` sem parar o pipeline. O novo encoder começa por keyframe; o espectador refaz o decodificador (`VideoReceiver`) no primeiro keyframe do novo formato e descarta deltas de formato desconhecido (~200 ms sem imagem).
  - **Trilhas:** `TRACK_VIDEO` (formato implícito, só para versões ≤ 0.22.12) e `TRACK_VIDEO_TAGGED = 3` (byte de formato no cabeçalho de cada stream de GOP). Cada quadro só vai a quem decodifica o seu formato (`PeerInvite::decodes`).
  - **Versões ≤ 0.22.12** montam um único decodificador, para `offer.codec`: o convite nomeia `CodecSwitch::offered()` (H.264 com GPU) e elas recebem só esse formato (`PeerInvite::offered`).
  - **Fator de bitrate (`VideoFormat::bitrate_factor`):** H.264/VP8 `1.0`, H.265 `0.75`, AV1 `0.6`; `Adaptive::set_format` escala os limiares da escada.
- **Captura e Decodificação GStreamer (`src/media.rs`, `src/viewer.rs`):**
  - **Mesmo codec no benchmark e na transmissão:** `test_performance` e `Broadcast::start` usam a mesma política `janjinha_core::codec::candidates` (Automático sem GPU = OpenH264 se instalado, senão VP8; com GPU = H.264 por hardware → VP8). Antes o benchmark media VP8 enquanto a transmissão usava OpenH264 e a capacidade era chutada.
  - **Fila antes do decodificador (`DecodeGate`):** deltas atrasados (> 350 ms na fila) são descartados por GOP inteiro e **keyframes nunca são descartados**; a `queue` só vaza acima de 2 s, como reserva.
  - **Windows:** `d3d11screencapturesrc` + `amfh264enc` / `mfh264enc` (com `bitrate` e `max-bitrate` dinâmicos) + `d3d11h264dec`.
  - **Linux:** `pipewiresrc` (Wayland) / `ximagesrc` (X11) + `vah264enc` (se disponível) → `openh264enc` → `vp8enc`; decodificação `avdec_h264` → `openh264dec` / `vp8dec`.
  - **Áudio:** Opus `48 kHz` estéreo (`10–20 ms`), `opusparse ! opusdec` (com fallback caso `opusparse` falte em ambiente dev).
- **Salas e Diretório Descentralizado (`src/room.rs`, `src/nostr.rs`, `src/directory.rs`):**
  - Salas P2P sobre Iroh com reconexão automática (`MAX_RECONNECT_ATTEMPTS = 20`, teto `30s` + jitter `0..1500 ms`) e timeouts adaptativos por estágio (`5s` LAN / `15s` relay Internet / `6s` handshake).
  - Descoberta via eventos **Nostr** (`kind 30078` NIP-78, Schnorr `k256`), separando `WRITE_RELAYS` (`damus`, `nos.lol`, `offchain.pub`, `nostr.mom`) de `READ_RELAYS` (inclui `relay.primal.net`), com timeout de `5s` e backoff por relay (`5s → 120s`).
- **Diagnósticos (`src/diagnostics.rs`):** logs em texto `.log` + sidecar estruturado `.jsonl` (`[app]`, `[moq]`, `[pcc]`, `[vídeo]`, `[mídia]`, `[sala]`, `[nostr_publish]`, `[perfil]`). `GST_DEBUG` configurável via `JANJINHA_GST_DEBUG` ou `GST_DEBUG`.
  - **Rota por conexão (`[moq]`):** toda conexão iroh começa pelo relay e só depois passa para o caminho direto (hole punching), então o `rota=` da linha `conectado via QUIC/MoQ` quase sempre diz `relay`. A rota real está nas linhas `rota mudou: relay → direto` (registradas na hora da troca) e `rota=… · rtt=…` (a cada 30 s, com perda de quadros e fps decodificado por espectador). Com 2 espectadores o `rtt` do `[pcc]` é o do espectador mais próximo (mediana inferior).

---

## 2. Mapa de Módulos

- `src/main.rs` — entrypoint, CLI (`--lan`, `--test-pattern`, `--no-browser`, `--moq-bench-pub`, `--moq-bench-sub`), servidor HTTP local.
- `src/moq.rs` — `Publisher`, `SubscriberState`, `spawn_subscriber`, `PeerTelemetry`, benchmark loopback (`in_process_moq_loopback_baseline`).
- `src/media.rs` — pipeline GStreamer de captura/encode, `Codec::set_bitrate` (`bitrate` + `max-bitrate`), `is_video_keyframe`, `Broadcast::monitor`.
- `src/viewer.rs` — pipeline GStreamer de reprodução (`build_playback_branches`, `VideoReceiver`, `video_decoder`, `decodable_formats`, `VideoOutput::resize`), `Viewer::drop`.
- `src/quality.rs` — reexporta o controlador de `janjinha-core` e mantém `measure_upload` (rede).
- `crates/janjinha-core/` — lógica de decisão **sem GStreamer/iroh/egui**, testável em qualquer máquina e com relógio injetado (`now: Instant`): `quality` (`Adaptive::adjust_pcc(now, Signals)`, `PROFILE_STEPS`, `smaller_profile`), `preset` (`Preset`, `PRESETS`), `keyframe` (`KeyframePacer`), `codec` (`VideoEncoder`, `VideoCodec`, `VideoFormat`, `candidates`, `negotiate`, `CodecSwitch`), `playback` (`DecodeGate`), `delivery` (`FrameDelivery`, `broadcast_loss`), `route` (`RouteLog`: quando registrar a rota). Testes de comportamento pela API pública em `crates/janjinha-core/tests/`.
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
10. **Keyframes forçados (`src/media.rs`):** nunca empurrar `ForceKeyUnit` direto no pipeline nem passar ao `moq::Publisher` um gatilho sem ritmo; todo pedido passa por `paced_keyframes` (`KeyframePacer`), e o appsink de vídeo deve chamar `keyframe_produced` a cada keyframe.
11. **Streams QUIC (`src/moq.rs`):** manter `MAX_CONCURRENT_UNI_STREAMS >= 512` e nunca aguardar `open_uni()` sem `timeout`.
12. **Codec (`src/media.rs`):** benchmark e transmissão escolhem o codec só por `janjinha_core::codec::candidates`; não reintroduzir escolhas separadas.
13. **Fila do decodificador (`src/viewer.rs`):** não voltar a limitar a `playback_video_queue` em ~350 ms com `leaky=downstream` (descarta o keyframe do GOP); o descarte é do `DecodeGate`.
14. **Telemetria compatível (`src/moq.rs`):** campos novos de `ControlMsg` são opcionais com `#[serde(default, skip_serializing_if = "Option::is_none")]` (ex.: `newest_pts_ms`), para que versões antigas e novas continuem se entendendo na mesma sala.
15. **Perda agregada pelo pior espectador (`src/media.rs`):** não voltar a agregar `loss_frac` pela mediana; um espectador a 7 fps some na mediana e o bitrate nunca cai para ele.
16. **60 fps primeiro (`janjinha-core::quality`):** não reintroduzir degraus de 30 fps na escada (a rede só baixa resolução) nem perfis iniciais de 30 fps para máquinas que fazem `720p60`; `30 fps` só pelo teto de encoder limitado por quadro. `Broadcast::monitor` aplica `adaptive.profile(nominal)`, não `smaller_profile(nominal, step)` (que ignora o teto de fps).
17. **Caminho de GPU no Windows (`encode_branch`, `src/media.rs`):** a captura D3D11 deve chegar ao encoder por hardware em `memory:D3D11Memory` (o `d3d11download` repassa memória de GPU quando o encoder aceita); não colocar `videoconvert` nem caps de memória de sistema antes do encoder de GPU (cópia GPU → CPU → GPU por quadro, coberta pelo teste `a_d3d11_capture_reaches_the_gpu_encoder_without_a_cpu_copy`).
18. **Convite e versões antigas (`src/moq.rs`, `src/media.rs`):** o convite nomeia sempre `CodecSwitch::offered()`, nunca o codec em uso (uma versão ≤ 0.22.12 monta o decodificador uma vez, para `offer.codec`); espectador sem `decoders` recebe só `PeerInvite::offered`, na `TRACK_VIDEO`.
19. **Formato do quadro vem dos caps (`src/media.rs`):** o appsink de vídeo marca cada quadro com `wire_format(caps)`, não com o codec com que a transmissão começou, e `force_keyframe` procura o `video_encoder` a cada pedido: o encoder muda durante a transmissão.
20. **Troca de encoder (`swap_encoder`, `follow_viewers`):** iniciar a cadeia nova (`set_state(Playing)`, fora do pipeline) antes de segurar e remover a atual, para que um encoder que não inicia não derrube o vídeo; segurar os quadros com um probe `BLOCK_DOWNSTREAM` e esperar o quadro em trânsito com um probe `IDLE` antes de mexer na cadeia antiga (um probe `IDLE` sozinho só bloqueia enquanto o callback roda: o quadro que chega ao encoder antigo durante o desligamento volta `FLUSHING` e a fonte ao vivo pausa para sempre, sem erro, em 0 fps; coberto por `the_stream_survives_repeated_encoder_swaps`); levar a cadeia antiga a `NULL` (a GPU tem poucas sessões de encoder). Convites pendentes (`Connecting`) não entram na decisão (senão todo convite derruba a transmissão para H.264).
21. **Fim das cadeias de encoder (`wire_tail`):** terminar com `capsfilter caps=...` (caps soltas no fim de uma descrição de `bin_from_description` falham com "no element") e repetir os cabeçalhos a cada keyframe (`h264parse`/`h265parse config-interval=-1`), para que um espectador possa começar em qualquer GOP.
22. **`Adaptive::set_format`** após todo `Adaptive::new` (`open`, `update_bitrate`) e a cada troca de codec.

---

## 4. Convenções de Build, Testes e Release

- **Versionamento:** a cada atualização funcional, incrementar `version` em `Cargo.toml`, atualizar `Cargo.lock` (`cargo test` / `cargo check`), adicionar seção no `CHANGELOG.md` e criar uma **nova tag** (`v0.22.x`). Nunca sobrescrever tags antigas após publicadas.
- **Git Push:** **nunca** executar `git push` diretamente (a chave SSH exige passphrase); sempre informar ao usuário o comando exato (`git push origin main && git push origin v0.22.x`).
- **TDD:** lógica de decisão nova vai para `crates/janjinha-core` com `now: Instant` injetado; escreva um teste de comportamento pela API pública (`crates/janjinha-core/tests/`), veja falhar, implemente o mínimo, e faça um commit por fatia verde.
- **CI (`.github/workflows/tests.yml`):** a cada push/PR roda `janjinha-core` no Ubuntu sem GStreamer e `cargo test --locked --workspace` em `debian:bookworm` com GStreamer.
- **Velocidade do CI (`tests.yml`, `release.yml`):** o cache do GitHub Actions é por ref: uma tag só restaura o que foi salvo nela mesma ou no `main`, nunca em outra tag. Por isso o `release.yml` também roda em push no `main` (compila e empacota; o job `release` só roda em tags) e todo `Swatinem/rust-cache` usa `save-if: github.ref == 'refs/heads/main'` (caches por branch esgotariam os 10 GB do repositório e expulsariam os do `main`). Sem isso, cada tag compila as ~660 dependências do zero (10–15 min). No Windows o SDK do GStreamer fica enxuto em `C:\gstreamer-sdk` (sem `.pdb`, `.a`, `include` e `share`: 0,3 GB em vez de 2,1 GB), cacheado por `GST_VERSION`; o NSIS instala em segundo plano durante a compilação, e não há `msvc-dev-cmd` (`RC` aponta para o `rc.exe` do Windows SDK). No Linux o Rust instala em paralelo com o `apt`. O perfil `release` não usa LTO entre crates: mesmo com todas as dependências em cache, `lto = "thin"` reotimiza as ~660 crates a cada build (5m25s em vez de 2m06s com 4 jobs).
- **Testes principais:**
  - `cargo test --locked -p janjinha-core` — escada de qualidade, ritmo de keyframes, escolha de codec, perfil inicial (`starting_quality`), `DecodeGate` e perda por quadro (não precisa de GStreamer). O teste em malha fechada `a_viewer_on_a_900_kbps_path_keeps_full_frame_rate_after_settling` simula um espectador numa rota estreita.
  - `cargo test --locked -p janjinha-core quality::` — testes originais do PCC (agora em `janjinha-core`; sem `-p` o comando roda só o app e não encontra nenhum).
  - `cargo test --locked moq::` — inclui perda por quadro ponta a ponta (`a_viewer_on_a_clean_path_reports_no_frame_loss`, `a_viewer_that_gets_only_the_start_of_each_gop_reports_frame_loss`) e compatibilidade da telemetria com versões antigas (`telemetry_stays_compatible_with_older_peers`).
  - `cargo test --locked moq::` — inclui créditos de stream (`a_viewer_slow_to_drain_does_not_stall_30_s_of_audio_groups`) e timeouts de `open_uni` de vídeo/áudio.
  - `cargo test --locked moq::` — loopback MoQ in-process (`JANJINHA_LOOPBACK_SECS=300` para soak de 5 min).
  - `cargo test --locked h264parse_keyframes_flow_through_moq` — H.264 real (`h264parse`) sobre MoQ.
  - `cargo test --locked a_d3d11_capture_reaches_the_gpu_encoder_without_a_cpu_copy` — Windows: captura D3D11 chega ao encoder por hardware em memória de GPU (pulado sem encoder D3D11).
  - `cargo test --locked h264_appsrc_negotiates_without_capsfilter_error` — negociação `appsrc` H.264.
  - `cargo test --locked friends::` — formatação `GB`/`MB`/`MB/s`.
  - `cargo test --locked avatar::` — avatares GIF/PNG/WebP até `100 KiB`.
  - `cargo test --locked nostr::` e `directory::` — NIP-78/Schnorr (`nostr_relays_accept_kind_30078_writes -- --ignored --nocapture` testa escrita ao vivo nos relays).
  - `cargo test --locked -p janjinha-core --test codec_switch` — quando trocar de codec e qual codec o convite nomeia.
  - `cargo test --locked a_broadcast_runs_the_best_codec_its_viewers_decode` — ponta a ponta (pulado sem encoders H.265 e H.264 de GPU): começa em H.265, convite pendente e espectador novo não trocam o codec, a entrada de um espectador antigo leva para H.264 e os dois continuam vendo imagem.
  - `cargo test --locked the_encoder_changes_while_the_broadcast_runs`, `an_encoder_that_cannot_start_leaves_the_running_one_in_place` e `the_stream_survives_repeated_encoder_swaps` — troca de encoder ao vivo (40 trocas seguidas sem a fonte parar).
  - `cargo test --locked a_viewer_keeps_showing_pictures_when_the_broadcast_switches_codec` — o espectador refaz o decodificador na troca.
  - `cargo test --locked a_viewer_joining_mid_stream_decodes_` — H.265/AV1 de cada encoder disponível decodificam a partir de qualquer GOP.
  - `cargo test --locked each_viewer_gets_only_the_formats_it_decodes` — cada espectador recebe só os formatos que decodifica.
  - Teste B (dois processos): `./janjinha --lan --moq-bench-pub` e `./janjinha --lan --moq-bench-sub "<offer>"`.
