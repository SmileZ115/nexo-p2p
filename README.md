# Nexo P2P

Compartilhe a tela e o som do PC durante uma partida. O transmissor é um aplicativo Rust para **Windows 11 e Linux x86-64**. Os amigos assistem em um player HTML no Chrome ou Edge. O vídeo e o áudio vão diretamente aos espectadores por WebRTC.

## Abrir o aplicativo

- **Windows 11**. Extraia todo o ZIP e execute `Nexo.exe`. Mantenha a janela do programa aberta durante a transmissão.
- **Linux**. Marque o AppImage como executável nas propriedades do arquivo ou use os comandos abaixo. O pacote inclui GStreamer e foi compilado para glibc 2.36 ou posterior, como no Debian 12, no Ubuntu 24.04 e em distribuições recentes.

```sh
chmod +x Nexo-P2P-0.2.0-linux-x86_64.AppImage
./Nexo-P2P-0.2.0-linux-x86_64.AppImage
```

Se a distribuição estiver sem FUSE, abra com `./Nexo-P2P-0.2.0-linux-x86_64.AppImage --appimage-extract-and-run`. Em X11, o aplicativo lista as telas da sessão. Em Wayland, escolha a tela no seletor do sistema. O Wayland precisa do PipeWire e de um backend do `xdg-desktop-portal` com suporte a ScreenCast, como o do GNOME, KDE ou wlroots. Para o som no Linux, mantenha o PulseAudio ou o PipeWire com `pipewire-pulse` e o cliente PulseAudio instalados.

## Transmitir

1. Escolha a tela e a qualidade e clique em **Iniciar transmissão**. O áudio vem da saída padrão do sistema, como o fone ou os alto-falantes usados pelo jogo.
2. Use **Baixar player** para obter `Nexo-Assistir.html` e envie o arquivo aos amigos uma vez. Cada um abre o arquivo no Chrome ou Edge.
3. Gere **Novo convite** para cada pessoa. Envie o código pelo chat que vocês já usam. Seu amigo cola o código no player, clica em **Gerar resposta** e devolve a resposta. Cole-a no seu painel e clique em **Conectar amigo**.
4. Quem assiste pode clicar em **Ativar som**. Use **Encerrar transmissão** para fechar todas as conexões.

O convite expira em dez minutos e serve para uma pessoa. Compartilhe os códigos em conversa privada, pois eles incluem endereços para a conexão.

## Qualidade e conexão

| Perfil | Vídeo até | Envio nominal por espectador |
| --- | --- | --- |
| 720p30 | 1280 × 720 a 30 fps | 3,1 Mb/s |
| 1080p30 | 1920 × 1080 a 30 fps | 5,1 Mb/s |
| 1080p60 | 1920 × 1080 a 60 fps | 8,1 Mb/s |

O som é Opus estéreo a 128 kb/s. Há uma codificação por transmissão e uma conexão por espectador. Com três amigos em 1080p60, são cerca de 25 Mb/s de upload antes da margem para o protocolo e o jogo. No Windows, o aplicativo usa H.264 na GPU quando o Windows oferece um encoder compatível. A alternativa é VP8 na CPU, usada também no Linux.

O STUN público ajuda a descobrir um caminho direto. O app dispensa conta, VPN, domínio e hospedagem. Redes com NAT restritivo, alguns tipos de CGNAT ou firewalls podem impedir a conexão P2P. O modo `--lan` elimina a consulta STUN para testar na mesma rede.

## Diagnosticar

No painel do transmissor, abra **Diagnóstico → Baixar log**. Peça ao amigo o arquivo de **Baixar log** no player. Os horários usam UTC. Os registros do aplicativo incluem a versão, a fonte de captura, os candidatos ICE por tipo, o estado WebRTC, FPS, bitrate, pico de áudio e estatísticas de rede quando disponíveis. Os logs do player incluem quadros descartados, travamentos e o estado de reprodução do áudio. Aplique o mesmo identificador curto de amigo para comparar os dois registros.

| Sintoma | O que procurar no log |
| --- | --- |
| A conexão falha ou demora | Compare `[ice]` no convite e na resposta. Se houver apenas candidatos locais, verifique se cada rede permite UDP direto. Observe se o ICE chega a `Connected` ou `Completed`. |
| Imagem com pouca fluidez | Compare FPS da captura com FPS do encoder. Se o encoder fica abaixo do alvo com a cena em movimento, teste um perfil menor. Se o envio mantém FPS e o player registra perdas ou travamentos, verifique o upload e os registros de rede. |
| Áudio ausente ou muito baixo | Compare o pico na captura com o `[áudio]` no player. Com som em reprodução no jogo, confirme que ele usa a saída padrão. Um log que indica reprodução muda aponta para o botão **Ativar som** ou o volume do player. |
| Tela preta | Confira a tela escolhida. No Windows, tente janela sem bordas se o jogo usa fullscreen exclusivo. No Wayland, confirme se o portal aceitou a tela. |

O transmissor também guarda um log por execução em `${XDG_STATE_HOME:-~/.local/state}/nexo-p2p/` no Linux ou `%LOCALAPPDATA%\NexoP2P\Logs\` no Windows. O caminho aparece no painel. A variável `NEXO_LOG_DIR` permite escolher outro local. Os arquivos são locais, sem gravação de tela, áudio, códigos de convite ou endereços IP.

## Código-fonte

- `src/display.rs` e `src/capture.rs` selecionam a tela e obtêm autorização do Wayland quando necessária.
- `src/media.rs` monta a captura, a codificação e as conexões WebRTC.
- `src/diagnostics.rs` e `src/metrics.rs` guardam eventos e medem mídia e rede.
- `src/main.rs` serve o painel local. `src/signal.rs` codifica os convites e respostas.
- `ui/` contém o painel e o player HTML. `packaging/linux/` contém os arquivos de empacotamento do AppImage.

### Compilar

No Linux, instale Rust estável, `pkg-config`, os pacotes de desenvolvimento do GStreamer 1.22+ e os plugins de base, good, bad e nice. Instale também o plugin PipeWire do GStreamer em Wayland. No Debian e derivados, os pacotes de desenvolvimento são `libgstreamer1.0-dev`, `libgstreamer-plugins-base1.0-dev` e `libgstreamer-plugins-bad1.0-dev`. O plugin PipeWire é `gstreamer1.0-pipewire`.

```sh
cargo build --release --locked
./target/release/nexo-p2p
```

No Windows, instale Rust estável, as ferramentas C++ do Visual Studio e o runtime e SDK x86-64 **MSVC** do GStreamer. Selecione os componentes de rede, D3D11, WASAPI, Media Foundation, RTP, VP8 e Opus. Ajuste o caminho abaixo à instalação do GStreamer.

```powershell
$env:Path = "C:\gstreamer\1.0\msvc_x86_64\bin;$env:Path"
$env:PKG_CONFIG_PATH = "C:\gstreamer\1.0\msvc_x86_64\lib\pkgconfig"
cargo +stable-x86_64-pc-windows-msvc build --release --locked
.\target\release\nexo-p2p.exe
```

### Preparar o AppImage

Depois de compilar para Linux x86-64, use a raiz com as bibliotecas e os plugins do GStreamer que devem entrar no pacote. Para distribuir com glibc 2.36, compile e empacote com o runtime Debian 12. O script inclui somente as bibliotecas usadas pelos plugins selecionados.

```sh
python3 packaging/linux/stage.py target/release/nexo-p2p /caminho/do/sysroot Nexo.AppDir
ARCH=x86_64 appimagetool --no-appstream Nexo.AppDir Nexo-P2P-0.2.0-linux-x86_64.AppImage
```

### Testar com mídia sintética

Execute `cargo run --locked -- --test-pattern --lan --no-browser`. Abra o endereço mostrado no terminal. O player de teste fica em `/assistir` nesse mesmo endereço.
