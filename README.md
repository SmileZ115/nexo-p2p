# Janjinha

Compartilhe a tela e o som do PC com amigos. O Janjinha é um aplicativo desktop em Rust para Windows 11 e Linux x86-64. Todos entram na mesma sala com um link de convite. O vídeo e o áudio seguem diretamente entre quem transmite e quem assiste por WebRTC.

## Abrir

- **Windows 11**. Extraia todo o ZIP e abra `Janjinha.exe`. Se o Windows informar que falta `VCRUNTIME140.dll` ou `MSVCP140.dll`, instale o Microsoft Visual C++ Redistributable x64. [Download oficial](https://aka.ms/vc14/vc_redist.x64.exe)
- **Linux**. O AppImage inclui GStreamer e requer glibc 2.36 ou posterior. Em Wayland, a sessão precisa de PipeWire e de um backend do `xdg-desktop-portal` com ScreenCast. Para o som, use PulseAudio ou PipeWire com `pipewire-pulse`.

```sh
chmod +x Janjinha-0.8.0-linux-x86_64.AppImage
./Janjinha-0.8.0-linux-x86_64.AppImage
```

Se a distribuição estiver sem FUSE, acrescente `--appimage-extract-and-run` ao comando.

O ZIP para Windows distribui um executável sem assinatura Authenticode. O SmartScreen pode mostrar um aviso de reputação ou de editor desconhecido. O SHA-256 do ZIP está na Release para conferir a integridade do download. Se o Histórico de proteção registrar uma detecção de malware, anote o nome da ameaça e o arquivo afetado para investigação. [SmartScreen](https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation)

## Sala, transmissões e convidados

1. Escolha seu nick e clique em **Criar sala**. O nick fica salvo e pode ser alterado em **Configurações → Perfil**.
2. Clique na seta de convite no canto inferior direito. O Janjinha mostra **Convite copiado**. Seus amigos podem colar o link em **Entrar em uma sala**.
3. Abra **Transmitir** para escolher tela, janela ou webcam, além da qualidade e da fonte de áudio. No Wayland, escolha a tela ou janela no seletor do sistema.
4. As transmissões ao vivo aparecem na grade com o botão **Assistir à transmissão**. Ative **Entrar automaticamente** em **Configurações → Geral** para iniciar a recepção assim que uma transmissão aparecer.

**Salas recentes** guarda as salas que você criou ou visitou. O criador pode reabrir uma sala com o mesmo convite usando as configurações salvas no computador. Os convidados podem voltar quando a sala estiver aberta. Se o endereço de uma sala local mudar, copie o convite atualizado.

O botão de duas pessoas no canto superior direito abre e fecha a lista de participantes. Na janela **Sala**, o botão ao lado de cada sala recente a remove do histórico. **Limpar histórico** remove todas, incluindo as chaves locais das salas criadas. Quando o endereço salvo de uma sala pela internet parar de funcionar, o Janjinha consulta a localização publicada pelo criador no Iroh. Atualize os dois lados para usar essa recuperação.

O convite curto funciona no Janjinha 0.7 ou posterior. Para quem usa uma versão entre 0.5 e 0.6, clique com o botão direito na seta e escolha **Copiar convite para versões antigas**. Em um desktop Linux com a associação `janjinha://` registrada, o link também abre o aplicativo.

**Configurações → Geral** permite desligar os avisos sonoros de entrada e saída da sala e das suas transmissões.

### Várias capturas e a grade

Use **+ Nova captura** para transmitir outras telas ou janelas ao mesmo tempo. Cada captura aparece na sala com seu áudio e seus controles de encerramento. O portal Wayland determina quais fontes estão disponíveis. Para compartilhar abas diferentes do navegador, abra cada aba em uma janela própria e selecione essas janelas em capturas separadas.

As webcams compatíveis aparecem na lista **Fonte de vídeo**. O Janjinha usa Video4Linux2 no Linux e Media Foundation no Windows, com formatos RAW e MJPEG. A fonte de áudio é escolhida separadamente.

Abra a captura ativa em **Transmitir** e escolha **Trocar vídeo** ou **Trocar áudio**. O Janjinha prepara a fonte e reconecta automaticamente quem já está assistindo. A troca pode interromper o vídeo por alguns segundos.

Em **Ajustar qualidade**, altere o bitrate da captura ativa na hora. Ao trocar a resolução ou os FPS, o Janjinha reaproveita a autorização da fonte e reconecta os espectadores à mesma transmissão.

A grade pode reproduzir até oito transmissões de amigos ao mesmo tempo. Uma transmissão ocupa a área principal e duas dividem o espaço. A grade se reorganiza conforme surgem mais transmissões. Arraste o título de um cartão para mudar a ordem. Ative **Mostrar minha transmissão na grade** para adicionar uma prévia local silenciosa. Ocultar essa prévia mantém os espectadores conectados.

Use o botão de minimizar no cabeçalho de um cartão que ainda mostra **Assistir à transmissão**. O cartão recolhido tem atalhos para assistir ou expandi-lo.

Passe o mouse sobre o vídeo para mostrar os controles.

- **Maximizar na grade** destaca um vídeo e **Tela cheia** ocupa o monitor. Os dois botões aparecem na grade. `Esc` sai da tela cheia.
- Clique no ícone de áudio para mutar ou reativar o som. Passe o mouse sobre o mesmo ícone para ajustar o volume. O ícone de som na barra do aplicativo silencia todas as transmissões.
- **Qualidade** oferece **Original**, **Econômica** e limites independentes de resolução e FPS. Os limites personalizados ficam disponíveis quando a sala e o transmissor usam a versão 0.6 ou posterior. Uma mudança de qualidade reconecta a sua recepção.
- **Abrir PiP** coloca o vídeo em uma janela separada e redimensionável. No Wayland, o compositor controla se ela fica sobre as demais janelas.
- **Estatísticas** abre um painel compacto com medições disponíveis e opção para copiá-las.
- **Sair** encerra a recepção e volta a mostrar o botão **Assistir à transmissão** no mesmo cartão.

### Escolher o áudio

- **Sistema inteiro** captura a mixagem da saída padrão, como o fone ou os alto-falantes em uso.
- **Um aplicativo** captura o som do aplicativo escolhido. Para assistir a um filme em chamada, escolha o player ou o navegador em que o filme toca. Deixe o Discord em um aplicativo separado.
- **Linux**. Comece a reprodução e clique em **Atualizar aplicativos** se o player não aparecer. A lista mostra os fluxos de reprodução. Se o app tiver mais de um, selecione o do filme. Se o fluxo acabar e o player abrir outro, encerre a transmissão e selecione a fonte novamente.
- **Windows 11**. Abra a janela do player e escolha-o na lista. A captura usa o áudio do processo e dos seus subprocessos.

Se o filme e o Discord estiverem misturados no mesmo fluxo de áudio ou no mesmo processo, use aplicativos separados para isolá-los.

## Qualidade e conexão

Na janela **Transmitir**, ajuste resolução, FPS e bitrate separadamente. **Usar recomendação** preenche os três campos. Com **Ajustar bitrate automaticamente**, o Janjinha adapta o bitrate conforme o orçamento de upload, a quantidade de conexões, a perda de pacotes e a taxa real de codificação.

Em **Configurações → Desempenho**, **Testar desempenho** mede a codificação de vídeo em 1080p e o upload. O teste público de upload envia até 3 MB de dados sintéticos. Salve o resultado para aplicar a recomendação às novas capturas. [Teste de velocidade da Cloudflare](https://speed.cloudflare.com/)

| Perfil | Vídeo até | Upload nominal por amigo |
| --- | --- | --- |
| 720p30 | 1280 × 720 a 30 fps | 3,1 Mb/s |
| 1080p30 | 1920 × 1080 a 30 fps | 5,1 Mb/s |
| 1080p60 | 1920 × 1080 a 60 fps | 8,1 Mb/s |

Em **Configurações → Áudio**, escolha o perfil Opus, o bitrate, mono ou estéreo, correção de perdas (FEC) e economia durante o silêncio (DTX). Em **Vídeo**, escolha VP8, OpenH264 ou Automático. O modo automático tenta H.264 por VA-API no Linux e Media Foundation no Windows quando há um codificador compatível.

Cada captura usa um codificador principal e uma conexão por espectador. A resolução e o FPS escolhidos são individuais. Cada perfil reduzido em uso acrescenta uma codificação compartilhada pelos espectadores daquele perfil. A carga de upload soma as conexões, e o ajuste automático de bitrate leva em conta o upload disponível. Em **Interface**, escolha um dos temas claros ou escuros.

O Janjinha limita a fila de quadros antes da codificação e usa blocos de áudio Opus de 10 ms. O receptor ajusta o buffer WebRTC conforme o jitter e os pacotes que chegam depois do prazo. Ao detectar perda, o receptor solicita um quadro completo para recuperar a imagem. O painel **Estatísticas** mostra o tamanho desse buffer. O atraso até aparecer na tela também depende da captura, da rede, da decodificação e da saída do espectador.

Os relays comunitários do Iroh conectam os participantes à sala quando necessário. A comunicação da sala é criptografada e transporta presença, catálogo e negociação. O vídeo e o áudio usam a conexão direta WebRTC com auxílio de STUN. O aplicativo dispensa VPN, conta, domínio e hospedagem própria. Alguns NATs, CGNATs ou firewalls podem impedir a conexão direta de mídia. Use `--lan` para montar uma sala na mesma rede e testar sem consultar os serviços externos. [Iroh](https://www.iroh.computer/)

## Logs e estatísticas

O Janjinha grava automaticamente os eventos de captura, conexão e mídia durante a sessão. O início do log registra a versão do sistema, a sessão gráfica e o compositor, CPU, RAM, GPUs e drivers detectáveis, além das versões dos componentes de captura e áudio. Cada captura registra o perfil solicitado, os elementos usados e os formatos negociados. A recepção registra o codec, o formato de vídeo decodificado, o formato da saída de áudio e as filas cheias. As métricas de RTP indicam perdas, jitter e pedidos de recuperação por faixa quando o backend fornece os dados. Veja ou copie a pasta de logs em **Configurações → Geral**. Os horários do log usam UTC. Os códigos de convite e o conteúdo transmitido ficam fora do log.

Abra **Estatísticas** no cartão da grade ou nas opções de uma captura ativa para consultar os dados da transmissão.

| Sintoma | Verificação |
| --- | --- |
| Wayland autoriza a tela e não aparece vídeo | Procure o nó PipeWire em `[portal]` e o primeiro erro em `[gstreamer]`. Confira o backend ScreenCast da sessão gráfica e a tela escolhida. |
| Imagem travando | Compare o FPS de captura, codificação e recepção. Confira as perdas e o upload disponível. |
| Áudio ausente | Veja o pico de áudio do transmissor e se o espectador recebe buffers. Em **Um aplicativo**, confirme se o som está tocando no fluxo selecionado. |
| Conexão falha | Se a sala não abrir, confira os eventos `[sala]`. Se ela abrir e o vídeo falhar, compare os candidatos e os estados ICE nos dois logs. |

Os arquivos ficam em `${XDG_STATE_HOME:-~/.local/state}/janjinha/` no Linux e em `%LOCALAPPDATA%\Janjinha\Logs\` no Windows. Em **Configurações → Geral**, você pode salvar outro caminho absoluto. `JANJINHA_LOG_DIR` também permite definir um caminho padrão.

## Código-fonte

- `src/desktop.rs` e `src/desktop/` contêm a interface, a grade e os controles. `src/viewer.rs` apresenta vídeo e áudio de outras pessoas e `src/preview.rs` exibe a prévia local.
- `src/capture.rs` e `src/display.rs` selecionam a fonte de vídeo. `src/audio/` contém o isolamento de áudio por plataforma.
- `src/room.rs` conecta os participantes e distribui o catálogo de transmissões. `src/media.rs` e `src/signal.rs` controlam a codificação e a negociação WebRTC.
- `src/diagnostics.rs` e `src/metrics.rs` registram os diagnósticos.

### Compilar e testar

No Linux, use Rust 1.91 ou posterior, `pkg-config`, `libpulse-dev`, `libgstreamer1.0-dev`, `libgstreamer-plugins-base1.0-dev` e `libgstreamer-plugins-bad1.0-dev`. O runtime usa os plugins GStreamer base, good, bad, nice, X11 e PipeWire, além do decodificador OpenH264 para assistir a transmissões H.264.

```sh
cargo build --release --locked
./target/release/janjinha --test-pattern --lan
```

Abra duas instâncias com `--test-pattern --lan` para conferir o convite de sala com vídeo e áudio sintéticos. `--no-browser` mantém o servidor local de testes utilizado pelas versões anteriores.

No Windows, use Rust estável, as ferramentas C++ do Visual Studio e o runtime e SDK **MSVC x86-64** do GStreamer 1.26 ou posterior com WASAPI2, D3D11, Media Foundation, RTP, VP8, OpenH264 e Opus.

```powershell
$env:Path = "C:\gstreamer\1.0\msvc_x86_64\bin;$env:Path"
$env:PKG_CONFIG_PATH = "C:\gstreamer\1.0\msvc_x86_64\lib\pkgconfig"
cargo +stable-x86_64-pc-windows-msvc build --release --locked
.\target\release\janjinha.exe
```

### Empacotar

Para o AppImage, compile com o sysroot Debian 12 e forneça as bibliotecas e os plugins correspondentes. `--pipewire-root` permite incluir o cliente PipeWire do Debian 12 Backports junto com o plugin de captura mais recente.

```sh
python3 packaging/linux/stage.py target/release/janjinha /caminho/do/sysroot Janjinha.AppDir --pipewire-root /caminho/do/pipewire
ARCH=x86_64 appimagetool --no-appstream Janjinha.AppDir Janjinha-0.8.0-linux-x86_64.AppImage
```

Para o Windows, forneça o executável compilado e a pasta da distribuição GStreamer MSVC x86-64. O script usa `objdump` para incluir as dependências DLL e os plugins usados.

```sh
python3 packaging/windows/stage.py target/release/janjinha.exe /caminho/do/gstreamer Janjinha
```
