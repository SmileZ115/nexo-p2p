# Componentes de terceiros

O ZIP para Windows inclui bibliotecas e plugins da distribuição oficial GStreamer 1.26.11 MSVC x86-64. As bibliotecas são vinculadas dinamicamente. A versão e o código-fonte dos componentes vêm da distribuição oficial e das receitas Cerbero. [Distribuição GStreamer](https://gstreamer.freedesktop.org/data/pkg/windows/1.26.11/msvc/) · [GStreamer 1.26.11](https://gitlab.freedesktop.org/gstreamer/gstreamer/-/tree/1.26.11) · [Receitas Cerbero](https://gitlab.freedesktop.org/gstreamer/cerbero/-/tree/1.26.11)

O AppImage inclui GStreamer 1.22, OpenH264 e os demais pacotes do runtime do Debian 12. O plugin de captura PipeWire 1.4.2 e seus componentes de cliente vêm do Debian 12 Backports. Os avisos dos pacotes ficam em `usr/share/janjinha/Licencas/`. [Pacotes-fonte Debian](https://sources.debian.org/) · [Runtime AppImage](https://github.com/AppImage/type2-runtime)

As versões das dependências Rust estão em `Cargo.lock`. egui, eframe e Iroh estão sob licença MIT ou Apache-2.0. [egui](https://github.com/emilk/egui/tree/0.31.1) · [Iroh](https://github.com/n0-computer/iroh/tree/v1.5.0)

A interface usa a paleta Catppuccin Mocha. [Catppuccin](https://github.com/catppuccin/catppuccin)

As opções de nick incluem Press Start 2P, Caveat Brush, Lilita One, Rubik Glitch, Bangers, Bubblegum Sans, Pirata One e Silkscreen sob a SIL Open Font License. Os avisos e os termos de cada fonte acompanham os pacotes e estão em `assets/fonts` no código-fonte.

O APK usa [WebRTC Android SDK](https://github.com/webrtc-sdk/android/tree/v144.7559.15) e o código do [projeto WebRTC](https://webrtc.googlesource.com/src/). Os avisos MIT e BSD são distribuídos em [android/licenses](android/licenses) e dentro do APK.

Os emotes de tag usam as ilustrações Twemoji sob CC BY 4.0. Os créditos e os termos acompanham os pacotes. [Twemoji](https://github.com/jdecked/twemoji/tree/v16.0.1)
