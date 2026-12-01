# Baseline de Performance — MoQ sobre Iroh QUIC

## Loopback no mesmo processo (`moq::tests::in_process_moq_loopback_baseline`)

- **Data:** 2026-12-01 (commit de referência `v0.22.0`, perfil `test` unoptimized + debuginfo)
- **Cenário:** `Publisher` e `Subscriber` no mesmo processo via `iroh::Endpoint` loopback (`lan = true`), 60 frames de vídeo (8 KiB/frame, keyframe a cada 30 frames) + 50 frames de áudio Opus (160 B/frame) a 60 fps.
- **Latência de conexão QUIC + handshake MoQ:** `30.49 ms`
- **Latência até o primeiro quadro:** `31.30 ms`
- **Entrega de quadros:** `60/60` vídeo (`100%`), `50/50` áudio (`100%`)
- **FPS efetivo:** `58.1 fps`
- **RTT QUIC medido:** `2.22 ms`
- **Uso de CPU do processo (transmissor + receptor juntos):** `111.78 ms` totais (`10.5%` de 1 núcleo durante `1.07s`)
