# Janjinha

Compartilhe a tela e o som do PC com amigos. O Janjinha é um aplicativo desktop em Rust para Windows 11 e Linux x86-64. Todos entram na mesma sala com um link de convite. O vídeo e o áudio seguem diretamente entre quem transmite e quem assiste por WebRTC.

## Abrir

- **Windows 11**. Baixe o `Setup.exe`, confirme a instalação e abra o Janjinha pelo menu Iniciar. O instalador coloca o aplicativo e o runtime de mídia em `Program Files\Janjinha`, cria atalhos e registra o desinstalador em **Aplicativos instalados**. Se o Windows informar que falta `VCRUNTIME140.dll` ou `MSVCP140.dll`, instale o Microsoft Visual C++ Redistributable x64. [Download oficial](https://aka.ms/vc14/vc_redist.x64.exe)
- **Linux**. O AppImage inclui GStreamer e requer glibc 2.36 ou posterior. Em Wayland, a sessão precisa de PipeWire e de um backend do `xdg-desktop-portal` com ScreenCast. Para o som, use PulseAudio ou PipeWire com `pipewire-pulse`.

```sh
chmod +x Janjinha-0.21.1-linux-x86_64.AppImage
./Janjinha-0.21.1-linux-x86_64.AppImage
```

Se a distribuição estiver sem FUSE, acrescente `--appimage-extract-and-run` ao comando.

O instalador para Windows não tem assinatura Authenticode. O SmartScreen pode mostrar um aviso de reputação ou de editor desconhecido. O SHA-256 do `Setup.exe` está na Release para conferir a integridade do download. Se o Histórico de proteção registrar uma detecção de malware, anote o nome da ameaça e o arquivo afetado para investigação. [SmartScreen](https://learn.microsoft.com/windows/apps/package-and-deploy/smartscreen-reputation)

## Sala, transmissões e convidados

1. Escolha seu nick e, se quiser, uma foto em GIF, PNG, JPEG ou WebP. Os dois ficam salvos no computador e podem ser alterados em **Configurações → Perfil → Identidade**. Na tela inicial, clique em **Criar sala** ou **Entrar em uma sala**.
2. Na sala, clique em **Copiar convite** ao lado do seu nick, no canto inferior esquerdo. Seus amigos podem colar o link em **Entrar em uma sala**.
3. Clique no ícone **Transmitir** e escolha **Transmitir tela inteira**, **Transmitir aplicativo** ou **Transmitir webcam**. Selecione o áudio ou marque **Sem áudio**. No Wayland, o seletor do sistema mostra as telas ou janelas que você pode compartilhar.
4. O Janjinha abre automaticamente as transmissões ao vivo da sala por padrão. Você pode mudar esse comportamento em **Configurações → Geral**. Quando estiver fora de uma transmissão, clique em **Assistir à transmissão** no seu cartão.

**Criar sala** lista as salas que você criou e permite reabri-las com o mesmo convite ou criar uma nova. **Entrar em uma sala** lista as salas que você visitou. Os convidados podem voltar enquanto a sala estiver aberta. Se o endereço de uma sala local mudar, copie o convite atualizado.

Clique no seu avatar ou nick no canto inferior esquerdo para editar o perfil. A fonte, a cor e o efeito do nick, a bio, as imagens, a moldura e a placa ficam salvos no computador. A lista de participantes exibe a placa escolhida em **Molduras e placas**. Fotos e banners aceitam GIF animado, PNG, JPEG e WebP. O Janjinha redimensiona as imagens e preserva até os primeiros 48 quadros de um GIF.

No desktop, **Configurações → Perfil** reúne as abas **Identidade**, **Nick e cores**, **Molduras e placas**, **Mini perfil** e **Badges**. O mini perfil mostra uma tag de até cinco caracteres com emote opcional. A data de membro é registrada quando você cria o perfil. Você pode ocultar essa data e as badges separadamente.

As badges de transmissão e audiência sobem aos 30 minutos, 1 hora, 5 horas e depois em intervalos que aumentam com a progressão. Passe o mouse sobre uma badge para ver o nível, seu tempo acumulado e o próximo patamar. O tempo de transmissão conta com pelo menos um espectador conectado, e o de audiência conta enquanto chegam quadros de vídeo. O aplicativo verifica a integridade do saldo e das recompensas no armazenamento local. O perfil também pode mostrar as badges de anfitrião, sala frequente, multitelas, coruja e LAN. A badge **Criador do Janjinha** exige ativação em **Configurações → Perfil → Badges**.

No **Mercadinho**, no canto inferior direito, use moedas para desbloquear molduras, fontes, efeitos, cores e placas. O saldo inicial de 145 moedas cobre uma escolha básica de cada categoria. A aba **Desafios** mostra o progresso e as recompensas. Níveis de badges e desafios concluídos dão moedas automaticamente uma vez no dispositivo. Equipe suas compras nas Configurações de perfil.

Na primeira abertura da 0.20.0 no desktop, o Janjinha carrega configurações novas e mostra **O que há de novo**. As configurações e salas recentes anteriores ficam no diretório antigo para quem voltar à versão anterior. Logs antigos continuam na pasta de diagnóstico.

No topo da sala, **Sair da sala** volta ao menu principal e o botão de participantes à direita abre a lista com os avatares. Clique em um participante para ver o mini perfil com nick, bio, foto e banner. Use **Limpar histórico** para excluir as entradas da lista aberta ou o botão ao lado de uma sala para excluir só aquela entrada. Apagar uma sala criada exclui também a chave local dessa sala. Quando o endereço salvo de uma sala pela internet parar de funcionar, o Janjinha consulta a localização publicada pelo criador no Iroh.

O convite curto funciona a partir do Janjinha 0.7. Em um desktop Linux com a associação `janjinha://` registrada, o link também abre o aplicativo.

**Configurações → Geral** permite desligar os avisos sonoros de entrada e saída da sala e das suas transmissões.

### Amigos, mensagens diretas e arquivos P2P

Abra **Amigos** no canto inferior direito para registrar um **@username** vinculado à sua chave pública Iroh. O nick continua sendo o nome de exibição. Os dois amigos precisam se adicionar, por **@username** ou pelo **código completo**. Se o diretório estiver fora do ar ou se você iniciar com `--lan`, use o código completo. O histórico das últimas 100 mensagens diretas por contato fica no seu dispositivo.

Na sala, abra **Arquivos da sala**, escolha um participante e selecione o arquivo. Fora da sala, use **Escolher arquivo…** na conversa com um amigo. O destinatário pode aceitar, escolher o destino ou recusar. As transferências têm progresso, velocidade e cancelamento. O Janjinha envia os arquivos em blocos e verifica BLAKE3 antes de gravar o resultado final. O destino precisa estar em um sistema de arquivos que suporte hard links, como NTFS ou ext4.

As duas pessoas precisam estar online ao mesmo tempo. Se uma sair, reenvie quando ela voltar. O Janjinha usa conexões Iroh criptografadas e não armazena mensagens ou arquivos na nuvem. Em redes restritivas, a transferência pode usar um relay comunitário Iroh e depender da disponibilidade e velocidade dessa rota. O TURN opcional serve apenas para a mídia WebRTC. O modo `--lan` desativa o diretório online e os relays.

### Convites e diretório

Use o botão direito em **Copiar convite** para copiar uma palavra-chave que expira após 15 minutos. Cole-a em **Entrar em uma sala**. O diretório guarda o convite criptografado. A palavra-chave contém o material para abrir o convite e deve ser compartilhada só com quem você quer convidar. Um clique normal copia o link completo. **Salas recentes** usa o histórico local e continua disponível sem o diretório.

O endereço padrão do Worker é `https://janjinha-directory.arthuuu.workers.dev`. Para trocar o diretório, defina o endereço HTTPS em **Configurações → Geral → Configurações avançadas → Diretório de contas e convites** ou com `JANJINHA_DIRECTORY_URL`. [Configuração do Worker](directory/README.md)

Na tela inicial, abra **Configurações** no canto inferior esquerdo. Em **Interface**, você pode trocar o desenho dos botões da barra de título entre **Estilo Janjinha**, **Estilo Mac** e **Padrão do sistema**.

### Várias capturas e a grade

Abra o menu **Transmitir** novamente para compartilhar outra fonte na mesma sala. Para compartilhar abas diferentes do navegador, abra cada aba em uma janela própria e selecione essas janelas em capturas separadas. A opção **Transmitir webcam** aparece quando há uma webcam compatível conectada. O Janjinha usa Video4Linux2 no Linux e Media Foundation no Windows, com formatos RAW e MJPEG.

A prévia local abre automaticamente e é silenciosa. Passe o mouse sobre ela para ver os controles de visualização e encerramento. Clique com o botão direito para ver as estatísticas ou trocar vídeo e áudio. A troca de fonte reconecta os espectadores à mesma transmissão. Ao minimizar a prévia, ela fica no cartão compacto. Ao sair da prévia, ela fica disponível no menu **Transmitir**. Os espectadores continuam assistindo em ambos os casos.

A grade pode reproduzir até oito transmissões de amigos ao mesmo tempo. Uma transmissão ocupa a área principal e duas dividem o espaço. A grade se reorganiza conforme surgem mais transmissões. Arraste o título de um cartão para mudar a ordem.

Use o botão de minimizar no cabeçalho de um cartão que ainda mostra **Assistir à transmissão**. O cartão recolhido tem atalhos para assistir ou expandi-lo.

Passe o mouse sobre o vídeo de um amigo para mostrar os controles de visualização, volume e saída. Abra **Estatísticas** no menu de clique direito.

- **Maximizar na grade** destaca um vídeo e **Tela cheia** ocupa o monitor. Os dois botões aparecem na grade. `Esc` sai da tela cheia.
- Clique no ícone de áudio para mutar ou reativar o som. Passe o mouse sobre o mesmo ícone para ajustar o volume.
- **Abrir PiP** coloca o vídeo em uma janela separada e redimensionável. No Wayland, o compositor controla se ela fica sobre as demais janelas.
- **Estatísticas** abre um painel compacto com medições disponíveis e opção para copiá-las.
- **Sair** encerra a recepção e volta a mostrar o botão **Assistir à transmissão** no mesmo cartão.

### Escolher o áudio

- **Sem áudio** envia apenas vídeo e dispensa acesso à saída de áudio.
- **Sistema inteiro** captura a mixagem da saída padrão, como o fone ou os alto-falantes em uso.
- **Aplicativos específicos** mostra uma lista com caixas de seleção. Marque o player, o navegador, o jogo ou qualquer combinação que deve ser ouvida; deixe Discord e outros programas desmarcados.
- **Linux**. O Janjinha lista o Zen e alguns outros players ou navegadores mesmo sem reprodução ativa. Se outro programa ainda não aparecer, comece a reprodução e clique em **Atualizar agora**. Uma captura de aplicativo começa em silêncio quando necessário e se reconecta automaticamente quando o aplicativo volta a reproduzir.
- **Windows 11**. Abra as janelas dos programas e marque-os na lista. Cada seleção captura o áudio do processo e dos seus subprocessos e todas são mixadas antes do Opus.

Se o filme e o Discord estiverem misturados no mesmo fluxo de áudio ou no mesmo processo, use aplicativos separados para isolá-los.

## Qualidade e conexão

Ao abrir, o Janjinha mede em segundo plano a capacidade de codificação em 1080p e o upload. Usa o último resultado salvo enquanto mede de novo. O teste de upload envia até 3 MB de dados sintéticos na rede pela internet. [Teste de velocidade da Cloudflare](https://speed.cloudflare.com/)

O perfil inicial combina o resultado do teste com as dimensões da fonte e o número de capturas. O alvo fica entre 30 e 60 FPS. Quando a fonte está ativa e a codificação fica abaixo de 30 FPS em amostras consecutivas, o Janjinha reduz a resolução. A resolução volta a subir gradualmente quando há margem. O jogo, o compositor e a rede ainda podem limitar os FPS reais.

Quem transmite pode clicar com o botão direito na própria prévia e abrir **Qualidade da transmissão** para ajustar resolução, FPS e bitrate ou voltar ao modo automático. Cada captura usa um codificador para todos os espectadores. No modo automático, uma perda confirmada em todas as rotas de espectadores pode reduzir o bitrate e o perfil compartilhados.

Em **Configurações → Áudio**, escolha o perfil Opus, o bitrate, mono ou estéreo, correção de perdas (FEC) e economia durante o silêncio (DTX). Em **Vídeo**, escolha VP8, OpenH264 ou Automático. O modo automático tenta H.264 por VA-API no Linux e tenta AMD AMF e Media Foundation no Windows antes do VP8. Em **Interface**, escolha um dos temas claros ou escuros.

O Janjinha limita a fila de quadros antes da codificação e usa blocos de áudio Opus de 10 ms. O receptor ajusta o buffer WebRTC conforme o jitter e os pacotes que chegam depois do prazo. Ao detectar perda, o receptor solicita um quadro completo para recuperar a imagem. O painel **Estatísticas** mostra o tamanho desse buffer e os FPS decodificados e exibidos. O atraso até aparecer na tela também depende da captura, da rede, da decodificação e da saída do espectador.

Os relays comunitários do Iroh conectam os participantes à sala quando necessário. A comunicação da sala é criptografada e transporta presença, catálogo e negociação. O vídeo e o áudio usam a conexão direta WebRTC com auxílio de STUN. O aplicativo dispensa VPN, conta, domínio e hospedagem própria. Alguns NATs, CGNATs ou firewalls podem impedir a conexão direta de mídia. Use `--lan` para montar uma sala na mesma rede e testar sem consultar os serviços externos. [Iroh](https://www.iroh.computer/)

Em redes onde a sala conecta, mas o vídeo falha em `ICE=Failed`, confira se o firewall permite o Janjinha e tente outra rede para isolar o problema. Se a conexão direta continuar indisponível, é possível configurar um servidor TURN próprio ou autorizado nos dois computadores. Salve o endereço `turns://USUARIO:SENHA@SERVIDOR:5349` em **Configurações → Geral → Configurações avançadas** e tente assistir novamente. Você também pode definir `JANJINHA_TURN_SERVER` no ambiente, que tem prioridade sobre a configuração salva. O Janjinha mantém os candidatos diretos e acrescenta a opção de retransmitir mídia via TURN. O modo LAN ignora essa configuração. O instalador não inclui um servidor TURN.

## Logs e estatísticas

O Janjinha grava automaticamente os eventos de captura, conexão e mídia durante a sessão. O início do log registra a versão do sistema, a sessão gráfica e o compositor, CPU, RAM, GPUs e drivers detectáveis, além das versões dos componentes de captura e áudio. Cada captura registra o perfil solicitado, os elementos usados e os formatos negociados. A recepção registra o codec, o formato de vídeo decodificado, o formato da saída de áudio e as filas cheias. As métricas de RTP indicam perdas, jitter e pedidos de recuperação por faixa quando o backend fornece os dados. Veja ou copie a pasta de logs em **Configurações → Geral**. Os horários do log usam UTC. Os códigos de convite e o conteúdo transmitido ficam fora do log.

Em **Configurações → Geral**, use **Abrir pasta de logs** para encontrar os registros. **Preparar relatório** salva uma cópia local sanitizada e permite descrever o erro. **Enviar relatório** envia a descrição, os dados do sistema e os eventos recentes diretamente ao Worker de diagnóstico do Janjinha. `REPORT_ENDPOINT_URL` permite usar outro endereço. O endereço da issue aparece no próprio aplicativo. A cópia local continua acessível caso o serviço não esteja configurado ou o envio falhe. Use **Salvar descrição na cópia** para incluir nela o texto que você escreveu. Consulte [a documentação da API de relatos](reporter/README.md) para configurar o endpoint.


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
- `src/room.rs` conecta os participantes e distribui o catálogo e os endereços assinados dos participantes. `src/direct.rs` gerencia mensagens diretas e arquivos P2P. `src/media.rs` e `src/signal.rs` controlam a codificação e a negociação WebRTC.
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
ARCH=x86_64 appimagetool --no-appstream Janjinha.AppDir Janjinha-0.21.1-linux-x86_64.AppImage
```

Para o Windows, forneça o executável compilado e a pasta da distribuição GStreamer MSVC x86-64. O estágio usa `objdump` para incluir as dependências DLL e os plugins usados. Em seguida, gere o instalador com NSIS.

```sh
python3 packaging/windows/stage.py target/release/janjinha.exe /caminho/do/gstreamer Janjinha
python3 packaging/windows/installer.py Janjinha Janjinha-0.21.1-Windows-x64-Setup.exe
```

## Android

A versão Android inicial cria salas, entra por convite, assiste e compartilha a tela com microfone opcional. O APK é para Android 10 ou superior em aparelhos ARM64. Consulte [as instruções do Android](android/README.md) para compilar o aplicativo.
