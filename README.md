# Janjinha

Compartilhe a tela e o som do PC com amigos. O Janjinha é um aplicativo desktop em Rust para Windows 11 e Linux x86-64. Todos entram na mesma sala com um link de convite. O vídeo e o áudio seguem diretamente entre quem transmite e quem assiste por WebRTC.

## Abrir

- **Windows 11**. Baixe o `Setup.exe`, confirme a instalação e abra o Janjinha pelo menu Iniciar. O instalador coloca o aplicativo e o runtime de mídia em `Program Files\Janjinha`, cria atalhos e registra o desinstalador em **Aplicativos instalados**. Se o Windows informar que falta `VCRUNTIME140.dll` ou `MSVCP140.dll`, instale o Microsoft Visual C++ Redistributable x64. [Download oficial](https://aka.ms/vc14/vc_redist.x64.exe)
- **Linux**. O AppImage inclui GStreamer e requer glibc 2.36 ou posterior. Em Wayland, a sessão precisa de PipeWire e de um backend do `xdg-desktop-portal` com ScreenCast. Para o som, use PulseAudio ou PipeWire com `pipewire-pulse`.

```sh
chmod +x Janjinha-0.14.0-linux-x86_64.AppImage
./Janjinha-0.14.0-linux-x86_64.AppImage
```

Se a distribuição estiver sem FUSE, acrescente `--appimage-extract-and-run` ao comando.

O instalador para Windows não tem assinatura Authenticode. O SmartScreen pode mostrar um aviso de reputação ou de editor desconhecido. O SHA-256 do `Setup.exe` está na Release para conferir a integridade do download. Se o Histórico de proteção registrar uma detecção de malware, anote o nome da ameaça e o arquivo afetado para investigação. [SmartScreen](https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation)

## Sala, transmissões e convidados

1. Escolha seu nick e clique em **Criar sala**. O nick fica salvo e pode ser alterado em **Configurações → Perfil**.
2. Clique na seta de convite no canto inferior direito. O Janjinha mostra **Convite copiado**. Seus amigos podem colar o link em **Entrar em uma sala**.
3. Clique no ícone **Transmitir** e escolha **Transmitir tela inteira**, **Transmitir aplicativo** ou **Transmitir webcam**. Selecione o áudio ou marque **Sem áudio**. No Wayland, o seletor do sistema mostra as telas ou janelas que você pode compartilhar.
4. O Janjinha abre automaticamente as transmissões ao vivo da sala por padrão. Você pode mudar esse comportamento em **Configurações → Geral**. Quando estiver fora de uma transmissão, clique em **Assistir à transmissão** no seu cartão.

**Salas recentes** guarda as salas que você criou ou visitou. O criador pode reabrir uma sala com o mesmo convite usando as configurações salvas no computador. Os convidados podem voltar quando a sala estiver aberta. Se o endereço de uma sala local mudar, copie o convite atualizado.

O botão de duas pessoas no canto superior direito abre e fecha a lista de participantes. Na janela **Sala**, o botão ao lado de cada sala recente a remove do histórico. **Limpar histórico** remove todas, incluindo as chaves locais das salas criadas. Quando o endereço salvo de uma sala pela internet parar de funcionar, o Janjinha consulta a localização publicada pelo criador no Iroh. Atualize os dois lados para usar essa recuperação.

O convite curto funciona a partir do Janjinha 0.7. Em um desktop Linux com a associação `janjinha://` registrada, o link também abre o aplicativo.

**Configurações → Geral** permite desligar os avisos sonoros de entrada e saída da sala e das suas transmissões.

### Várias capturas e a grade

Abra o menu **Transmitir** novamente para compartilhar outra fonte na mesma sala. Para compartilhar abas diferentes do navegador, abra cada aba em uma janela própria e selecione essas janelas em capturas separadas. A opção **Transmitir webcam** aparece quando há uma webcam compatível conectada. O Janjinha usa Video4Linux2 no Linux e Media Foundation no Windows, com formatos RAW e MJPEG.

A prévia local abre automaticamente e é silenciosa. Passe o mouse sobre ela para ver os controles de visualização e encerramento. Clique com o botão direito para ver as estatísticas ou trocar vídeo e áudio. A troca de fonte reconecta os espectadores à mesma transmissão. Ao minimizar a prévia, ela fica no cartão compacto. Ao sair da prévia, ela fica disponível no menu **Transmitir**. Os espectadores continuam assistindo em ambos os casos.

A grade pode reproduzir até oito transmissões de amigos ao mesmo tempo. Uma transmissão ocupa a área principal e duas dividem o espaço. A grade se reorganiza conforme surgem mais transmissões. Arraste o título de um cartão para mudar a ordem.

Use o botão de minimizar no cabeçalho de um cartão que ainda mostra **Assistir à transmissão**. O cartão recolhido tem atalhos para assistir ou expandi-lo.

Passe o mouse sobre o vídeo de um amigo para mostrar os controles de visualização, volume e saída. Abra **Qualidade** ou **Estatísticas** no menu de clique direito.

- **Maximizar na grade** destaca um vídeo e **Tela cheia** ocupa o monitor. Os dois botões aparecem na grade. `Esc` sai da tela cheia.
- Clique no ícone de áudio para mutar ou reativar o som. Passe o mouse sobre o mesmo ícone para ajustar o volume. O ícone de som na barra do aplicativo silencia todas as transmissões.
- **Qualidade** oferece **Original**, **Econômica** e limites independentes de resolução e FPS. Os limites personalizados ficam disponíveis quando a sala e o transmissor usam a versão 0.6 ou posterior. Uma mudança de qualidade reconecta a sua recepção.
- **Abrir PiP** coloca o vídeo em uma janela separada e redimensionável. No Wayland, o compositor controla se ela fica sobre as demais janelas.
- **Estatísticas** abre um painel compacto com medições disponíveis e opção para copiá-las.
- **Sair** encerra a recepção e volta a mostrar o botão **Assistir à transmissão** no mesmo cartão.

### Escolher o áudio

- **Sem áudio** envia apenas vídeo e dispensa acesso à saída de áudio.
- **Sistema inteiro** captura a mixagem da saída padrão, como o fone ou os alto-falantes em uso.
- **Aplicativos específicos** mostra uma lista com caixas de seleção. Marque o player, o navegador, o jogo ou qualquer combinação que deve ser ouvida; deixe Discord e outros programas desmarcados.
- **Linux**. Comece a reprodução e clique em **Atualizar aplicativos** se um programa silencioso ainda não aparecer. Os fluxos do PipeWire-Pulse são agrupados pelo aplicativo, casos genéricos como `WEBRTC VoiceEngine` usam o nome real do processo e a lista mostra o ícone instalado quando disponível. Pausar uma mídia não encerra mais a captura: o Janjinha mantém silêncio e reconecta sozinho quando o aplicativo cria um novo fluxo.
- **Windows 11**. Abra as janelas dos programas e marque-os na lista. Cada seleção captura o áudio do processo e dos seus subprocessos e todas são mixadas antes do Opus.

Se o filme e o Discord estiverem misturados no mesmo fluxo de áudio ou no mesmo processo, use aplicativos separados para isolá-los.

## Vídeo compartilhado da sala

Abra **Mídia** pelo botão de play/pause na barra inferior e escolha **Vídeo** ou **Música**. Links HTTPS diretos, como WebM e MP4 compatíveis, tocam no player nativo. O criador pode adicioná-los à sala, e cada participante pode selecionar **Assistir no Janjinha** ou usar o navegador como alternativa.

YouTube e links individuais do YouTube Music que aceitam incorporação tocam no player oficial em uma aba e podem ser sincronizados na sala. A disponibilidade de velocidades depende do vídeo. O botão Spotify abre o link no serviço oficial para reprodução individual. Para ouvir música ou assistir a um vídeo do PC, use **Arquivo**. O arquivo e seu caminho ficam locais.

O criador escolhe se todos podem pausar, mudar a posição e ajustar a velocidade e pode restringir cada participante na sessão ativa. Mudo e volume são individuais. Quem entra depois recebe a posição atual.

## Qualidade e conexão

Ao abrir, o Janjinha mede em segundo plano a capacidade de codificação em 1080p e o upload. Usa o último resultado salvo enquanto mede de novo. O teste de upload envia até 3 MB de dados sintéticos na rede pela internet. [Teste de velocidade da Cloudflare](https://speed.cloudflare.com/)

O perfil inicial combina o resultado com as dimensões da fonte e o número de capturas. O Janjinha tenta começar a 60 fps quando há margem para o jogo e para a codificação. Durante a transmissão, ele ajusta o bitrate com base no upload disponível, nas filas de envio e na perda de pacotes confirmada em leituras consecutivas. A primeira estatística de um espectador serve apenas como referência, porque ela pode trazer perdas acumuladas de antes da conexão. Como o perfil original é compartilhado, um único caminho ruim não reduz a qualidade dos demais; a redução global acontece quando todos os espectadores desse perfil indicam pressão. Se a pressão persistir, reduz a resolução antes de reduzir o FPS. O perfil volta a subir gradualmente quando a conexão e a codificação se estabilizam.

Em **Configurações → Áudio**, escolha o perfil Opus, o bitrate, mono ou estéreo, correção de perdas (FEC) e economia durante o silêncio (DTX). Em **Vídeo**, escolha VP8, OpenH264 ou Automático. O modo automático tenta H.264 por VA-API no Linux e Media Foundation no Windows quando há um codificador compatível.

Cada captura usa um codificador principal e uma conexão por espectador. A resolução e o FPS escolhidos são individuais. Cada perfil reduzido em uso acrescenta uma codificação compartilhada pelos espectadores daquele perfil. A carga de upload soma as conexões, e o ajuste automático de bitrate leva em conta o upload disponível. Em **Interface**, escolha um dos temas claros ou escuros.

O Janjinha limita a fila de quadros antes da codificação e usa blocos de áudio Opus de 10 ms. O receptor ajusta o buffer WebRTC conforme o jitter e os pacotes que chegam depois do prazo. Ao detectar perda, o receptor solicita um quadro completo para recuperar a imagem. O painel **Estatísticas** mostra o tamanho desse buffer e os FPS decodificados e exibidos. O atraso até aparecer na tela também depende da captura, da rede, da decodificação e da saída do espectador.

Os relays comunitários do Iroh conectam os participantes à sala quando necessário. A comunicação da sala é criptografada e transporta presença, catálogo e negociação. O vídeo e o áudio usam a conexão direta WebRTC com auxílio de STUN. O aplicativo dispensa VPN, conta, domínio e hospedagem própria. Alguns NATs, CGNATs ou firewalls podem impedir a conexão direta de mídia. Use `--lan` para montar uma sala na mesma rede e testar sem consultar os serviços externos. [Iroh](https://www.iroh.computer/)

Em redes onde a sala conecta, mas o vídeo falha em `ICE=Failed`, confira se o firewall permite o Janjinha e tente outra rede para isolar o problema. Se a conexão direta continuar indisponível, é possível configurar um servidor TURN próprio ou autorizado nos dois computadores. Defina `JANJINHA_TURN_SERVER` com a URI `turns://USUARIO:SENHA@SERVIDOR:5349` no ambiente antes de abrir o aplicativo. O Janjinha mantém os candidatos diretos e acrescenta a opção de retransmitir mídia via TURN. O modo LAN ignora essa configuração. O instalador não inclui um servidor TURN.

## Logs e estatísticas

O Janjinha grava automaticamente os eventos de captura, conexão e mídia durante a sessão. O início do log registra a versão do sistema, a sessão gráfica e o compositor, CPU, RAM, GPUs e drivers detectáveis, além das versões dos componentes de captura e áudio. Cada captura registra o perfil solicitado, os elementos usados e os formatos negociados. A recepção registra o codec, o formato de vídeo decodificado, o formato da saída de áudio e as filas cheias. As métricas de RTP indicam perdas, jitter e pedidos de recuperação por faixa quando o backend fornece os dados. Veja ou copie a pasta de logs em **Configurações → Geral**. Os horários do log usam UTC. Os códigos de convite e o conteúdo transmitido ficam fora do log.

Em **Configurações → Geral**, use **Abrir pasta de logs** para encontrar os registros. **Preparar relatório** salva um arquivo de diagnóstico local e abre um campo para descrever o erro. Quando a API de relatos está configurada, **Enviar relatório** cria a issue com a descrição, a tabela do ambiente e os eventos técnicos recentes sem exigir conta do GitHub. A credencial do GitHub fica somente no serviço e nunca no aplicativo. Sem a API, o Janjinha abre um formulário compacto no navegador para evitar o limite de tamanho de URL; esse modo alternativo exige uma conta do GitHub.


Abra **Estatísticas** no cartão da grade ou nas opções de uma captura ativa para consultar os dados da transmissão.

| Sintoma | Verificação |
| --- | --- |
| Wayland autoriza a tela e não aparece vídeo | Procure o nó PipeWire em `[portal]` e o primeiro erro em `[gstreamer]`. Confira o backend ScreenCast da sessão gráfica e a tela escolhida. |
| Imagem travando | Compare o FPS de captura, codificação e recepção. Confira as perdas e o upload disponível. |
| Áudio ausente | Veja o pico de áudio do transmissor e se o espectador recebe buffers. Em **Aplicativos específicos**, confirme se o programa está marcado e se o som chegou a tocar ao menos uma vez. |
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

Para o AppImage, compile com o sysroot Debian 12 e forneça as bibliotecas e os plugins correspondentes. `--pipewire-plugin` permite incluir um `libgstpipewire.so` mais recente e manter a biblioteca cliente da sessão Linux, evitando incompatibilidades com a configuração do sistema. `--pipewire-root` continua disponível quando também for necessário empacotar o cliente completo.

```sh
python3 packaging/linux/stage.py target/release/janjinha /caminho/do/sysroot Janjinha.AppDir --pipewire-plugin /caminho/do/libgstpipewire.so
ARCH=x86_64 appimagetool --no-appstream Janjinha.AppDir Janjinha-0.14.0-linux-x86_64.AppImage
```

Para o Windows, forneça o executável compilado e a pasta da distribuição GStreamer MSVC x86-64. O estágio usa `objdump` para incluir as dependências DLL e os plugins usados. Em seguida, gere o instalador com NSIS.

```sh
python3 packaging/windows/stage.py target/release/janjinha.exe /caminho/do/gstreamer Janjinha
python3 packaging/windows/installer.py Janjinha Janjinha-0.14.0-Windows-x64-Setup.exe
```
