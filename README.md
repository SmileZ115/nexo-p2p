# Janjinha

Compartilhe a tela e o som do PC com amigos. A Janjinha é um aplicativo desktop em Rust para Windows 11 e Linux x86-64. Os dois lados usam o mesmo aplicativo. O vídeo e o áudio seguem diretamente por WebRTC, com um convite para cada espectador.

## Abrir

- **Windows 11**. Extraia todo o ZIP e abra `Janjinha.exe`. Se o Windows informar que falta `VCRUNTIME140.dll` ou `MSVCP140.dll`, instale o Microsoft Visual C++ Redistributable x64. [Download oficial](https://aka.ms/vc14/vc_redist.x64.exe)
- **Linux**. O AppImage inclui GStreamer e requer glibc 2.36 ou posterior. Em Wayland, a sessão precisa de PipeWire e de um backend do `xdg-desktop-portal` com ScreenCast. Para o som, use PulseAudio ou PipeWire com `pipewire-pulse`.

```sh
chmod +x Janjinha-0.4.0-linux-x86_64.AppImage
./Janjinha-0.4.0-linux-x86_64.AppImage
```

Se a distribuição estiver sem FUSE, acrescente `--appimage-extract-and-run` ao comando.

## Compartilhar e assistir

1. Escolha o nick que seus amigos verão. Na barra inferior, clique no ícone **Transmitir** para escolher a fonte de vídeo, a qualidade e o áudio. Dê um nome à captura se quiser. Ao iniciar no Wayland, escolha a fonte no seletor do sistema.
2. Selecione a captura, clique em **Novo convite** e em **Copiar convite**. Envie o código pelo chat de vocês.
3. Seu amigo usa o ícone **Assistir**, cola o convite, gera a resposta e a copia na grade. Ele devolve esse código para você.
4. Cole a resposta na captura correspondente e clique em **Conectar amigo**. Cada convite serve para um espectador, dura dez minutos e contém os endereços usados na negociação. Compartilhe-o em conversa privada.

### Várias capturas e a grade

Use **+ Nova captura** para transmitir outras telas ou janelas ao mesmo tempo. Cada captura tem seus convites, áudio e controles de encerramento. O portal Wayland determina quais fontes estão disponíveis. Para compartilhar abas diferentes do navegador, abra cada aba em uma janela própria e selecione essas janelas em capturas separadas.

A grade pode receber até oito transmissões de amigos. Uma transmissão ocupa a área principal e duas dividem o espaço. A grade se reorganiza conforme surgem mais transmissões. Arraste a alça de um cartão para mudar a ordem. Ative **Mostrar minha transmissão na grade** para adicionar uma prévia local silenciosa. Ocultar essa prévia mantém os espectadores conectados.

- **Maximizar** destaca um vídeo. Use **Voltar à grade** para ver os demais e **Tela cheia** para ocupar o monitor. `Esc` sai da tela cheia.
- **Mutar**, **Ativar som** e **Volume** afetam apenas a transmissão escolhida. O volume vai de 0% a 150%.
- **Abrir PiP** coloca o vídeo em uma janela separada e redimensionável. No Wayland, o compositor controla se ela fica sobre as demais janelas.
- **Estatísticas** abre um painel compacto com medições disponíveis e opção para copiá-las.
- **Sair** encerra a recepção daquele vídeo e áudio. Para voltar, peça um novo convite e use **Entrar em transmissão**.

### Escolher o áudio

- **Sistema inteiro** captura a mixagem da saída padrão, como o fone ou os alto-falantes em uso.
- **Um aplicativo** captura o som do aplicativo escolhido. Para assistir a um filme em chamada, escolha o player ou o navegador em que o filme toca. Deixe o Discord em um aplicativo separado.
- **Linux**. Comece a reprodução e clique em **Atualizar aplicativos** se o player não aparecer. A lista mostra os fluxos de reprodução. Se o app tiver mais de um, selecione o do filme. Se o fluxo acabar e o player abrir outro, encerre a transmissão e selecione a fonte novamente.
- **Windows 11**. Abra a janela do player e escolha-o na lista. A captura usa o áudio do processo e dos seus subprocessos.

Se o filme e o Discord estiverem misturados no mesmo fluxo de áudio ou no mesmo processo, use aplicativos separados para isolá-los.

## Qualidade e conexão

Em **Automático**, a Janjinha escolhe a resolução e o FPS iniciais com base no orçamento de upload, nos núcleos disponíveis por captura e no codificador. Durante a transmissão, ajusta o bitrate conforme a quantidade total de conexões, a perda de pacotes e a taxa real de codificação.

Você pode informar o upload disponível ou clicar em **Medir upload**. O botão usa o teste público da Cloudflare e envia até 3 MB de dados sintéticos. Em zero, o modo automático usa um orçamento inicial conservador e os sinais disponíveis da transmissão. [Teste de velocidade da Cloudflare](https://speed.cloudflare.com/)

| Perfil | Vídeo até | Upload nominal por amigo |
| --- | --- | --- |
| 720p30 | 1280 × 720 a 30 fps | 3,1 Mb/s |
| 1080p30 | 1920 × 1080 a 30 fps | 5,1 Mb/s |
| 1080p60 | 1920 × 1080 a 60 fps | 8,1 Mb/s |

O áudio é Opus estéreo a 128 kb/s. A Janjinha codifica cada captura uma vez e envia por uma conexão por espectador. Em **Configurações**, você pode ativar a codificação por hardware. A Janjinha tenta H.264 por VA-API no Linux e Media Foundation no Windows quando há um codificador compatível. VP8 na CPU é usado quando a opção está desativada ou a GPU não inicia.

O STUN público auxilia a conexão direta. O aplicativo dispensa VPN, conta, domínio e hospedagem. Alguns NATs, CGNATs ou firewalls podem impedir a conexão direta. Use `--lan` para testar dentro da mesma rede sem consultar STUN.

## Logs e estatísticas

A Janjinha grava automaticamente os eventos de captura, conexão e mídia durante a sessão. Veja ou copie a pasta de logs em **Configurações** ou pelo ícone de pasta da barra inferior. Abra **Estatísticas** no cartão da grade ou nas opções de uma captura ativa para consultar os dados da transmissão. Os horários do log usam UTC. Os códigos de convite e o conteúdo transmitido ficam fora do log.

| Sintoma | Verificação |
| --- | --- |
| Wayland autoriza a tela e não aparece vídeo | Procure o nó PipeWire em `[portal]` e o primeiro erro em `[gstreamer]`. Confira o backend ScreenCast da sessão gráfica e a tela escolhida. |
| Imagem travando | Compare o FPS de captura, codificação e recepção. Confira as perdas e o upload disponível. |
| Áudio ausente | Veja o pico de áudio do transmissor e se o espectador recebe buffers. Em **Um aplicativo**, confirme se o som está tocando no fluxo selecionado. |
| Conexão falha | Compare os tipos de candidatos e os estados ICE nos dois logs. |

Os arquivos ficam em `${XDG_STATE_HOME:-~/.local/state}/janjinha/` no Linux e em `%LOCALAPPDATA%\Janjinha\Logs\` no Windows. Em **Configurações**, você pode salvar outro caminho absoluto, além de escolher a fonte de áudio e o volume iniciais. `JANJINHA_LOG_DIR` também permite definir um caminho padrão.

## Código-fonte

- `src/desktop.rs` e `src/desktop/` contêm a interface, a grade e os controles. `src/viewer.rs` apresenta vídeo e áudio de outras pessoas e `src/preview.rs` exibe a prévia local.
- `src/capture.rs` e `src/display.rs` selecionam a fonte de vídeo. `src/audio/` contém o isolamento de áudio por plataforma.
- `src/media.rs` contém codificação e WebRTC. `src/signal.rs` codifica os convites e respostas.
- `src/diagnostics.rs` e `src/metrics.rs` registram os diagnósticos.

### Compilar e testar

No Linux, use Rust 1.85 ou posterior, `pkg-config`, `libpulse-dev`, `libgstreamer1.0-dev`, `libgstreamer-plugins-base1.0-dev` e `libgstreamer-plugins-bad1.0-dev`. O runtime usa os plugins GStreamer base, good, bad, nice, X11 e PipeWire, além do decodificador OpenH264 para assistir a transmissões H.264.

```sh
cargo build --release --locked
./target/release/janjinha --test-pattern --lan
```

Abra duas instâncias com `--test-pattern --lan` para conferir a troca de convites com vídeo e áudio sintéticos. `--no-browser` inicia apenas o servidor local de diagnóstico utilizado pelos testes da versão anterior.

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
ARCH=x86_64 appimagetool --no-appstream Janjinha.AppDir Janjinha-0.4.0-linux-x86_64.AppImage
```

Para o Windows, forneça o executável compilado e a pasta da distribuição GStreamer MSVC x86-64. O script usa `objdump` para incluir as dependências DLL e os plugins usados.

```sh
python3 packaging/windows/stage.py target/release/janjinha.exe /caminho/do/gstreamer Janjinha
```
