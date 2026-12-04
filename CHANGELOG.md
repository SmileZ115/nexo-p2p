# Changelog

## Janjinha 0.22.18

- **A verificação de rede diz se amigos conseguem chegar até você (`janjinha-core::network`, `src/network.rs`):** numa chamada a quatro todos apareciam com "NAT comum", mas um amigo conectava direto com todos e outro ficava no relay com todos menos esse. "NAT comum" só diz que o roteador mantém a mesma porta para cada destino; não diz se ele deixa entrar quem não foi chamado. Quem tem a porta aberta conecta direto com qualquer um, e quem não deixa entrar nada só conecta direto com quem tem a porta aberta. Agora o Janjinha pergunta ao roteador por UPnP, sem mudar nada nele:
  - **Porta aberta para amigos:** se o roteador abriu a porta de mídia para este PC (o Janjinha já pede isso sozinho por UPnP), se o UPnP dele não abriu, ou se ele não tem UPnP ligado. Conselho: ativar o UPnP no roteador ou encaminhar a porta UDP de mídia.
  - **Na frente do roteador:** se o endereço de Internet do roteador está na faixa de CGNAT da operadora (`100.64.0.0/10`), nenhuma porta aberta no roteador chega até você (conselho: pedir IP público à operadora ou IPv6); se é um endereço privado, há outro roteador na frente, em geral o modem da operadora (conselho: modo bridge).
  - Aparece em Configurações → Geral → Conexão direta, na linha `[rede]` `Conexão direta · … · porta aberta=… · na frente do roteador=…` e no mapa de rotas da sala (`caiozera: IPv6 só túnel · NAT comum · sem UPnP · CGNAT`), sem nenhum endereço IP. Versões anteriores ignoram os campos novos.
  - A procura pelo roteador sai de cada placa de rede ao mesmo tempo: com Radmin VPN, Hamachi, ZeroTier ou o adaptador do WSL, o Windows podia mandar a procura para a placa errada e o roteador nunca respondia.
- **O instalador libera o Janjinha no firewall do Windows:** o aviso do Windows, no "Permitir", só libera redes privadas (e muitas redes de casa ficam marcadas como públicas), e o "Cancelar" cria regras que bloqueiam o Janjinha para sempre. Com isso, mesmo com a porta aberta no roteador, o pacote de um amigo era descartado pelo Windows. Agora o instalador troca as regras do Janjinha por uma que libera UDP em qualquer rede; o desinstalador a remove.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.17

- **A atualização automática volta a funcionar.** A release 0.22.16 saiu com os arquivos da 0.22.14 (a tag foi criada no commit errado): o Janjinha baixava, instalava, reabria na 0.22.14 e oferecia a mesma atualização de novo, para sempre (e quem estava na 0.22.15 voltava para a 0.22.14). A 0.22.17 traz tudo o que a 0.22.16 deveria trazer (sondas de rota para o repasse por amigos).
  - O Janjinha só oferece uma release cujo instalador é da mesma versão da tag; uma release com arquivos de outra versão é ignorada e registrada em `[atualização]`, sem banner.
  - O build de release para quando a tag não é `v` + a versão do `Cargo.toml`.
- **O instalador fecha o Janjinha antes de copiar os arquivos (Windows):** a atualização abre o instalador 2 s depois de pedir para o Janjinha fechar. Se ele ainda estava fechando, o instalador silencioso pulava os arquivos em uso e terminava como se tivesse dado certo, e o Janjinha reabria na versão antiga. Agora o instalador espera até 20 s o Janjinha fechar, depois o encerra (na instalação manual, pergunta antes); um arquivo que continua em uso faz a instalação falhar, em vez de ser pulado.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.16

- **O repasse por amigos agora acha quem pode repassar mesmo entre espectadores que não se assistem (`janjinha-core::probe`, `src/network.rs`, `src/moq.rs`):** numa chamada a três, um espectador ficou os 13 min no relay (250 ms, caindo para 1–25 fps) enquanto o outro assistia direto a 6 ms, e os dois tinham caminho direto entre si (5 ms numa sessão anterior). O repasse não aconteceu (`nenhum amigo pode repassar`) porque a sala só conhecia a rota de quem tem conexão de mídia, e os dois espectadores não assistiam um ao outro. Agora cada app mantém uma conexão ociosa ("sonda de rota") com cada membro da sala: o iroh faz o hole punching nela como em qualquer conexão e continua tentando o caminho direto enquanto ela está aberta, e a rota entra no mapa da sala e no plano de repasse.
  - Só uma ponta de cada par disca (o id menor). Sonda que não conecta espera 30 s, dobrando até 8 min; uma que ficou aberta 2 min ou mais é reaberta na hora.
  - Cada membro publica o relay em que o seu ponto de mídia é encontrado (campo opcional `relay` no relatório de rede), nunca os endereços IP: o iroh descobre os endereços diretos pela própria conexão via relay. Versões anteriores ignoram o campo e não recebem sondas.
  - Sonda que não conecta gera uma linha `[rede]` `Sonda de rota com … não conectou · …`.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.15

- **A live não cai mais quando a troca de codec encontra um encoder que recusa o vídeo (`src/media.rs`):** em algumas placas (visto numa Radeon RX 460) o encoder AMF inicia, mas recusa o formato do vídeo quando ele chega. No começo da transmissão isso já tinha saída (a live começava pelo Media Foundation), mas na troca ao vivo, quando entrava um espectador que não decodifica H.265, a transmissão ligava o `amfh264enc`, todo quadro voltava `not-negotiated` e a captura parava em ~1 s (`Falha na captura (Windows · DXGI) · Internal data stream error`), a cada nova live. Agora o encoder novo recebe o formato do vídeo antes de substituir o atual; se recusar, a transmissão continua no encoder em uso e a troca tenta o próximo (`mfh264enc`). Cada encoder recusado gera uma linha `[vídeo]` `Não foi possível iniciar … · … recusou o vídeo …`.
- **A trilha baixa (simulcast) começa pelo encoder que a trilha alta usa:** na mesma placa ela tentava sempre o AMF primeiro e falhava a cada início, sem passar para o Media Foundation.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.14

- **Amigos repassam a transmissão para quem ficou no relay (`janjinha-core::forwarding`, `src/desktop/rooms.rs`, `src/moq.rs`):** quando o hole punching entre dois amigos falha, o espectador ficava no relay (0,02–0,7 Mb/s, RTT de 3–20 s, `480×270` travando a cada 10–20 s) enquanto os pares diretos recebiam 5–7 Mb/s em `1080p60`. Agora, depois de 10 s no relay, o espectador passa a receber a transmissão através de um amigo que tem conexão direta com as duas pontas e já a assiste direto. O amigo repassa os mesmos quadros, sem recodificar, e os pedidos de keyframe sobem para quem transmite.
  - Cada membro publica na sala a rota para cada amigo (direto ou relay, RTT, há quanto tempo, quanto recebe) e o que assiste. Todos calculam o mesmo plano, mas só o espectador age, e o amigo confere se ainda tem cópia livre e caminho direto antes de aceitar.
  - O amigo que repassa continua até sair, perder um caminho direto ou entregar menos de 90% por 10 s enquanto outro amigo entrega mais. Recusa, falha ou fim do repasse: o espectador volta direto na hora e aquele amigo não é pedido de novo por 30 s (dobrando até 8 min).
  - **Configurações → Geral → "Repassar transmissões para amigos sem conexão direta":** ligado por padrão, uma cópia por vez, do upload de quem repassa.
  - O codec da transmissão leva em conta quem assiste pelo repasse: o amigo informa o que ele e quem recebe dele decodificam (campo opcional `decoders` na telemetria).
  - Usa as mensagens de sempre da sala: versões anteriores continuam funcionando na mesma sala, só não repassam nem pedem repasse.
- **Espectador no relay não fica mais dezenas de segundos atrás (`janjinha-core::lag`, `src/moq.rs`):** numa rota mais estreita que a transmissão, os quadros se acumulavam na fila e o espectador ficava 20, 50 s atrás, travando. Agora, quando a fila passa de meio segundo além do atraso normal da rota, aquele espectador recebe só o começo de cada GOP que a rota comporta (nunca keyframe pela metade, áudio sempre inteiro, e pelo menos um keyframe a cada 2 s), e o limite sai sozinho quando a rota volta a dar conta. Numa rota de relay simulada de 500 kb/s o espectador fica a ~2 s da transmissão, em vez de mais de 50 s.
- **Simulcast: um espectador numa rota ruim não derruba a qualidade dos outros (`janjinha-core::simulcast`, `src/media.rs`, `src/moq.rs`):** um único encoder serve todos e segue o pior espectador, então um amigo no relay levava quem estava em rota direta para `270p`. Agora, enquanto algum espectador perde mais de 25% dos quadros, a transmissão codifica também uma trilha baixa (até `960×540@60`, no máximo 2,5 Mb/s, com escada de qualidade, pacer de keyframes e keyframe periódico próprios), e cada trilha ajusta o bitrate só pelos seus espectadores: quem está em rota direta continua em `1080p60`.
  - O espectador muda de trilha sempre num keyframe da trilha nova, sem imagem quebrada, e volta para a alta depois de 10 s sem perda (quem cai de novo espera 1, 2, 4 e até 8 min antes de tentar outra vez).
  - A trilha baixa só começa se a alta tem folga: não ao lado de uma trilha alta em `540p60` ou menos, limitada a 30 fps ou com o encoder atrasado. Se a alta passa a atrasar por causa dela, a baixa para e só é tentada de novo depois de 2 min (dobrando até 16 min). Ela continua 2 min depois que o último espectador sai, para quem oscila não esperar um encoder começar.
  - Um encoder da trilha baixa que falha não chega à captura: só a trilha baixa para, e os espectadores dela voltam para a alta no keyframe seguinte. Quando a transmissão troca de codec, a trilha baixa é refeita no codec novo.
  - Versões 0.22.12 e anteriores recebem sempre a trilha alta. Uma linha `[pcc]` quando a trilha baixa começa e outra quando para, com o motivo.
- **Um ponto de mídia por app, em porta UDP fixa (`src/moq.rs`):** todas as transmissões e inscrições usam o mesmo endpoint, então cada par de amigos faz hole punching uma vez e as conexões seguintes reaproveitam o caminho direto. A porta UDP fica salva e é reaberta no início seguinte, então uma porta encaminhada no roteador continua valendo.
- **Verificação de rede (Configurações → Geral → Conexão direta):** diz se o UDP sai, se o IPv6 é nativo ou só túnel Teredo/6to4 e se o NAT muda a porta por destino, com o que fazer: ativar o IPv6 no roteador, pedir IPv6 à operadora, encaminhar a porta UDP de mídia.
- **Rotas visíveis:** a lista de participantes mostra a rota até cada amigo (direto ou relay, com RTT), e o log `[rede]` registra o mapa de rotas da sala e o plano de repasse.
- **Avançado:** `JANJINHA_RELAYS` soma relays próprios (`https`) aos da n0, e `JANJINHA_CC=bbr3` liga o controle de congestionamento BBR3 nas conexões de mídia (padrão continua Cubic).

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.13

- **H.265 (HEVC) e AV1 pela GPU, escolhidos por espectador:** a transmissão com GPU começa no codec mais eficiente que a placa codifica (AV1, depois H.265, depois H.264; VP8 por software como último recurso) e acompanha quem está assistindo. Na mesma qualidade, H.265 precisa de ~25% menos bitrate que H.264 e AV1 de ~40% menos, então a escada de qualidade promove a resolução com menos banda (fator de bitrate `0,75` em H.265 e `0,6` em AV1): numa rota estreita o espectador fica em uma resolução maior a 60 fps.
  - **Cada espectador diz o que decodifica (`src/moq.rs`, `src/viewer.rs`):** ao entrar, o espectador informa os formatos que seu computador decodifica (campo opcional `decoders`; o decodificador é o da GPU quando existe: D3D11 no Windows, VA-API no Linux). A transmissão usa o codec mais eficiente que todos os espectadores conectados decodificam (`janjinha-core::codec::CodecSwitch`): um espectador que não decodifica o codec atual provoca a troca na hora; a volta para o codec mais eficiente espera 10 s com todos decodificando, para que entradas e saídas em sequência custem uma troca só. Convites ainda não respondidos não contam.
  - **Troca de codec ao vivo (`src/media.rs`):** o encoder é trocado sem parar a transmissão, e o novo começa por um keyframe; no espectador, a imagem para por ~200 ms e o decodificador é refeito sozinho no primeiro keyframe do novo formato. Um encoder que não inicia (GPU sem sessões livres, por exemplo) não derruba o vídeo: o encoder em uso continua e aquele codec não é tentado de novo.
  - **Compatível com 0.22.12 e anteriores:** essas versões montam um único decodificador, para o codec que o convite nomeia. O convite sempre nomeia um codec que elas decodificam (H.264 com GPU, mesmo com a transmissão em H.265 ou AV1) e elas recebem só esse formato; a entrada de uma delas leva a transmissão para H.264. As versões novas recebem o vídeo numa trilha que identifica o formato de cada GOP.
  - **Encoders de GPU:** AMD AMF (`amfh265enc`, `amfav1enc`) e Media Foundation (`mfh265enc`, NVIDIA e Intel) no Windows; VA-API (`vah265enc`, `vaav1enc`) no Linux. O teste de desempenho mede o codec com que a transmissão começa.
  - **Pacotes:** o instalador do Windows passa a incluir o decodificador de AV1 por software (`dav1d`). No Linux (AppImage), H.265 e AV1 são decodificados pela VA-API; sem ela, o espectador recebe H.264.
- **Imagem de teste (`--test-pattern`) usa a GPU** quando a codificação por hardware está ligada, como uma transmissão de tela.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.12

- **Fim do espectador a 5–8 fps com 0% de perda (rota mais estreita que o bitrate):** numa rota mais lenta que o bitrate (relay ou upload limitado do transmissor), o espectador recebia o keyframe e o começo de cada GOP e o resto era cortado quando o GOP seguinte começava. Nenhum grupo inteiro se perdia, então a perda ficava em 0% e o bitrate nunca caía (Felipe assistindo o Caio a 7 fps enquanto outro espectador via 30). Agora:
  - **Perda por quadro (`janjinha-core::delivery`, `src/moq.rs`):** a telemetria do espectador informa o horário (`pts`) do quadro de vídeo mais novo recebido (campo opcional `newest_pts_ms`, ignorado pelas versões 0.22.11 e anteriores). O transmissor compara os quadros enviados até esse instante com os recebidos, sem contar como perdidos os quadros ainda em trânsito. A perda do espectador passa a ser a maior entre a perda por grupo e a perda por quadro.
  - **O pior espectador define o bitrate (`src/media.rs`):** a perda da transmissão era a mediana entre espectadores; com dois espectadores a mediana é o menor valor, e 85% de quadros perdidos por um aparecia como 0%. Como um único encoder serve todos, o bitrate agora segue o espectador que mais perde: todos mantêm o fps cheio, na resolução que a rota mais lenta comporta. O RTT continua pela mediana.
  - **Perda corta o bitrate mesmo com o encoder atrasado (`janjinha-core`):** a trava de CPU congelava o bitrate sempre que o encoder ficava abaixo do fps alvo, e era verificada antes da perda de rede. Num PC rodando jogo o encoder fica atrasado quase o tempo todo, então o espectador na rota lenta nunca recebia um bitrate menor. A perda e a congestão agora são tratadas primeiro; a trava continua impedindo o bitrate de subir enquanto o encoder está sufocado.
  - **Degrau que o encoder desce ganha o bitrate do degrau (`janjinha-core`):** descer de degrau pelo encoder mudava só a resolução (`480×270` ainda mirando `6000 kb/s`). Agora a descida limita o bitrate ao teto daquele degrau (`4500 kb/s` em `720p60` … `700 kb/s` em `270p60`).
  - **Sem gagueira a cada 20 s numa rota estreita (`janjinha-core`):** o controle cortava na perda, esperava 10 s, subia de novo acima do que a rota aguenta e perdia quadros outra vez, para sempre. A primeira perda ainda espera só a histerese normal; cada nova tentativa de subida que falha segura o bitrate no último valor sem perda por 1, 2, 4 e até 8 min. As falhas são esquecidas após 10 min sem perda, e a espera termina na hora quando um espectador sai da sala (a rota estreita pode ter sido a dele). Num teste em malha fechada com uma rota de `900 kb/s`, o espectador perde quadros em 3 amostras após o primeiro minuto, em vez de 27, e estabiliza em `360p60` a ~`680 kb/s`.
- **60 fps primeiro (`janjinha-core`, `src/media.rs`):** a escada abria mão do fps antes da resolução (`1080p60 → 1080p30 → 720p60 → 720p30 → 540p30 …`), então uma rota de `900 kb/s` terminava em `540p30` e um encoder preso em 45 de 60 fps caía direto para `30 fps`. Agora todos os degraus são de 60 fps: `1080p60 → 720p60 → 540p60 → 360p60 → 270p60` (promovem em `4500`, `2500`, `1400` e `700 kb/s`), e o bitrate mínimo mantém `270p60`, então a rede sozinha nunca derruba os 60 fps (a rota de `900 kb/s` agora fica em `360p60`).
  - **Encoder que não dá conta:** primeiro tenta uma resolução menor (`720p60` tem menos pixels por segundo que `1080p30`). Se o encoder faz praticamente os mesmos quadros no degrau menor (menos de 1,5×), o limite é por quadro, como quando um jogo segura a GPU, e diminuir a imagem não adianta: volta para a resolução maior a `30 fps` e tenta `60 fps` de novo após 2, 4, 8 e 16 min (uma tela de loading traz os 60 fps de volta). A `30 fps`, só resta baixar a resolução.
  - **Transmissão automática começa a 60 fps:** o perfil inicial também é o teto da escada, e o benchmark escolhia `1080p30` para máquinas que codificam `1080p` entre 37 e 71 fps ou com upload abaixo de ~10 Mb/s, deixando a transmissão inteira em `30 fps`. Agora máquinas a partir de 72 fps começam em `1080p60` (se o upload comporta `4500 kb/s`) e as demais, a partir de 18 fps, em `720p60`.
- **Logs mostram a rota de verdade (`src/moq.rs`, `janjinha-core::route`):** toda conexão começa pelo relay e passa para o caminho direto quando o hole punching funciona, mas a rota só era registrada no momento da conexão (quase sempre `rota=relay`). Agora os dois lados registram cada troca de rota quando ela acontece (`rota mudou: relay → direto`) e, a cada 30 s, a rota atual com o RTT; o transmissor inclui a perda de quadros e o fps decodificado de cada espectador, e o espectador inclui o fps decodificado e os kb/s recebidos.
- **Teste de regressão do caminho de GPU no Windows (`src/media.rs`):** a captura D3D11 já chega ao encoder por hardware (`amfh264enc` / `mfh264enc`) em memória de GPU, sem cópia pela CPU; um teste agora garante que continue assim. Quando um jogo ocupa a GPU do transmissor e o encoder não acompanha, o fps cai por falta de GPU, não por esse caminho.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.11

- **Correção do 0 fps em rotas lentas (relay) — créditos de stream QUIC (`src/moq.rs`):** o espectador agora aceita `512` streams unidirecionais abertos (antes `100`, que esgotavam em ~9 s com RTT de relay de 12 s porque o áudio abre 1 stream a cada 100 ms), e `open_uni` passou a ter timeout: o vídeo descarta o GOP (contado como perdido, com pedido de keyframe) após `2,5 s` e o áudio descarta o grupo de 100 ms após `250 ms`, em vez de travar o envio para sempre.
- **Escada de qualidade mais estável (`janjinha-core`):** um degrau só é abandonado quando o alvo cai abaixo de 3/4 do bitrate que o promove, então o primeiro corte após o slow-start não derruba mais `1080p60 → 720p60` e acabou o ping-pong `270p ↔ 360p`; encoder preso entre o piso e o alvo (ex.: 40–55 de 60 fps) por 10 s desce para `30 fps` (sem confundir fonte que entrega menos quadros com encoder lento); e um degrau que o encoder não sustentou só é retentado após 2, 4, 8 e até 16 min.
- **Sem tempestade de keyframes (`src/media.rs`):** todos os pedidos de keyframe de uma transmissão passam por um único ritmo: no máximo 1 IDR forçado por segundo, pedidos no intervalo são adiados (não perdidos) e um keyframe natural do GOP atende quem está esperando. Quem entra na sala continua recebendo a imagem na hora.
- **Linux: benchmark mede o codec usado (`src/media.rs`):** no modo Automático sem GPU, o teste de desempenho media VP8 enquanto a transmissão usava OpenH264, e a capacidade era chutada (`1080p60` em software, travando em ~45 fps). Agora os dois usam a mesma política de escolha de codec.
- **Espectador: keyframes nunca são descartados antes do decodificador (`src/viewer.rs`):** a fila de 350 ms com `leaky=downstream` descartava o quadro mais antigo — muitas vezes o keyframe do GOP — deixando a imagem borrada/congelada até o próximo. Agora deltas atrasados são descartados por GOP inteiro e keyframes sempre passam.
- **TDD e CI:** nova crate `janjinha-core` (sem GStreamer, com relógio injetado) com testes de comportamento, e workflow `tests.yml` rodando os testes a cada push/PR (núcleo no Ubuntu e suíte completa em Debian bookworm com GStreamer).

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.10

- **Correção da explosão de RTT e colapso para 270p/420 kb/s:**
  - **RTT da rota ativa (`src/moq.rs`):** `selected_path_rtt_ms` agora lê o RTT do caminho realmente selecionado pelo Iroh (`is_selected()`) em vez de `PathId::ZERO` (que podia continuar medindo o relay após o hole-punching). Logs de conexão MoQ agora registram `rota=direto` ou `rota=relay`.
  - **Controle de bufferbloat QUIC (`src/moq.rs`):** `bind_endpoint` limita `send_window` / `receive_window` / `stream_receive_window` na Internet, e `run_video_sender` reseta GOPs com 2+ gerações de atraso (`prev_stream.reset(1)`) para evitar acúmulo de vídeo velho na fila do relay.
  - **Suavização do gradiente de RTT no PCC (`src/quality.rs`):** RTT passa por EWMA (`alpha = 0.35`) e exige 2 amostras consecutivas de subida (`rtt_gradient > 0.50` com `smoothed_rtt >= 200 ms`) antes de cortar o bitrate por RTT.
  - **Agregação por mediana entre espectadores e tela parada no Wayland (`src/media.rs`):** `Broadcast::monitor` descarta telemetria velha (`> 9s`), agrega perda/RTT pela mediana para que 1 espectador em rota ruim não derrube a transmissão dos demais, e ignora `capture_fps < 4` (tela parada no Wayland) na detecção de saturação crítica de CPU.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.9

- **Correção de build `--locked` e testes:** sincronizado `Cargo.lock` com a versão do `Cargo.toml` (corrigindo a falha do `cargo build --release --locked` no GitHub Actions Linux e Windows), corrigido o teste `pcc_uses_10s_after_drop_then_5s_for_consecutive_recovery_steps` e adicionado skip limpo nos testes opcionais de GStreamer quando `jpegenc`/`vp8enc` não estão instalados no host local.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.8

- **Slow-start na Internet (`4500 kb/s`) e recuperação em `5s` por degrau consecutivo:** transmissões fora da LAN agora iniciam em `4500 kb/s` (evitando saturar a fila QUIC/relay com picos de `8000 kb/s` na entrada) e escalam conforme a rede responde; após a primeira janela limpa de `10s`, os degraus consecutivos de subida do PCC passam a usar `5s`, reduzindo pela metade o tempo de retorno para `720p30+`.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.7

- **Correção do travamento permanente em 270p/420 kb/s após congestão:** `PeerTelemetry` agora mede perda e congestão local por janela recente (`is_locally_congested()` com decaimento de 3s e `loss_frac` por delta de grupos) em vez de contadores cumulativos da sessão inteira, permitindo que o PCC volte a subir assim que a rede estabiliza.
- **Recuperação estável para 720p30+ e proteção de CPU/pior peer:** adicionada tolerância de jitter de `±2 fps` (ex.: `29/30`, `59/60`) na detecção de encoder saudável, floor proporcional ao alvo (`2/3` de `target_fps`, ex.: `40` para `60 fps` e `20` para `30 fps`), descida forçada de resolução após `30s` contínuos de saturação crítica de CPU (`< target_fps / 2`), exigido `rtt >= 120 ms` para corte por gradiente de RTT, agregação de perda/congestão pelo pior peer (`max(loss_frac)` e `any(congested)`), log de `gradient` em `[pcc]` e descida direta para `720p30` sem salto para `60 fps`.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.6

- **PCC com histerese de 10s, recuperação em degraus (`Bitrate → FPS → Resolução`) e trava de CPU:** após queda de bitrate ou a cada degrau subido, aguarda `>= 10s` com `loss == 0%` e `encoded_fps >= target_fps` antes de subir 1 único degrau (`+200..500 kb/s` até o teto do degrau atual, só promovendo FPS/resolução quando o bitrate atinge o teto com encoder saudável); se `encoded_fps < target_fps`, congela o bitrate atual até a CPU respirar.
- **Fallback automático de captura de áudio e métrica de quadros dropados:** tenta pipelines alternativos de captura de áudio no Windows (`wasapi2src` sem Discord → `wasapi2src` loopback → `wasapisrc` → somente vídeo) caso o dispositivo falhe ao iniciar, e corrige `frame_drop_report` para não acusar quedas quando a captura entrega mais FPS que o `target_fps`.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.5

- **PCC com recuperação rápida e escada 16:9 padrão:** quando a rede fica limpa (`loss < 1%`) por `>= 5s`, o PCC dobra o alvo rapidamente até o teto do perfil em vez de ficar preso em bitrate baixo; a redução de qualidade agora usa degraus 16:9 padrão (`1080p60`, `1080p30`, `720p60`, `720p30`, `540p30`, `360p30`, `270p30`) mantendo sempre `>= 30 fps`.
- **Estatísticas MoQ reais e logs estruturados:** corrigido `"Enviando para 1 · —"` e `"perda de vídeo —"` nas Estatísticas calculando `kbps` e `loss_frac` na telemetria do MoQ; adicionados logs `[pcc]`, `[vídeo]` (troca de resolução/fps) e `[mídia]` (`frames_dropados`).
- **Interface e efeitos:** removido o submenu instável `"Qualidade da transmissão"` (qualidade sempre automática com alvo `1080p60`), restaurado o brilho em 3 camadas do efeito **Neon** e suavizada a onda do efeito **Gummy** para tocar a cada `5s`.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.4

- **Teto dinâmico `max-bitrate` no encoder:** `Codec::set_bitrate` e a inicialização dos encoders H.264 (`amfh264enc`, `mfh264enc`, `vah264enc`, `openh264enc`) agora também atualizam `max-bitrate` junto com `bitrate` quando o PCC reduz a banda, evitando picos acima do alvo.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.3

- **Fim do leak de receptores zumbis e tempestade de keyframes no MoQ:** adicionado `SubscriberState::stop()` chamado no `Drop` do `Viewer` (encerrando imediatamente receptores antigos ao trocar qualidade ou reconectar), elevado `BUFFER_KEYFRAME_THRESHOLD_MS` para `450 ms` (acima dos `225 ms` normais da Internet), `GOP_WRITE_TIMEOUT` para `2500 ms`, e ignorada sobreposição normal de 1 GOP no QUIC sem contar como perda nem disparar `RequestKeyframe`.
- **Transferência de arquivos com seletor de pasta e unidades legíveis:** adicionado botão **Escolher pasta…** ao receber arquivos (nativo no Linux via portal e no Windows via `GetSaveFileNameW`), além de formatação automática em `GB`/`MB` para o tamanho e `MB/s` para a velocidade.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.2

- **Correção da exibição da foto de perfil (`88–100 KiB`):** corrigido o limite de decodificação de textura e miniatura em `avatar::decode` (`FULL_AVATAR_BYTES = 100 KiB` em vez de `ASSET_BYTES = 88 KiB`), que fazia fotos válidas entre `88 KiB` e `100 KiB` serem salvas mas não renderizadas na interface nem enviadas na miniatura da sala.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.1

- **Correção definitiva da recepção H.264/VP8/Opus via MoQ:** definidas caps fixas diretamente nos elementos `appsrc` de vídeo e áudio (removendo `capsfilter` intermediários sem evento `CAPS`), eliminando o erro `Filter caps do not completely specify the output format` (`capsfilterN`) ao abrir transmissões.
- **Detecção de quadros-chave H.264 no transmissor:** corrigida a identificação de keyframes quando o `h264parse` anexa SPS/PPS (`GST_BUFFER_FLAG_HEADER`) aos buffers IDR, eliminando a tela presa em "Aguardando imagem".
- **Estabilidade de sala, Nostr e perfil:** reconexão automática da sala com backoff exponencial, jitter e timeouts adaptativos (`5s` LAN / `15s` relay Internet), correção de assinatura Schnorr NIP-01 (`sign_raw`), separação `WRITE_RELAYS`/`READ_RELAYS`, empacotamento do `opusparse` e persistência imediata de avatar/banner nas Configurações.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.22.0

- **Novo transporte MoQ sobre Iroh QUIC:** substituído o WebRTC por Media over QUIC (MoQ) usando o Iroh como camada P2P com fallback automático via relay HTTPS/WebSocket — eliminando configurações de STUN/TURN e quedas de ICE.
- **Priorização áudio > vídeo e fim do vídeo derretido:** áudio Opus trafega em streams QUIC de prioridade máxima separados do vídeo; o vídeo usa 1 stream por GOP com descarte limpo de grupos atrasados e keyframe sob demanda via telemetria.
- **Controle de congestionamento PCC:** ajuste contínuo de bitrate baseado em função de utilidade (taxa de entrega, gradiente de RTT e descarte de grupos MoQ) antes de saturar filas.
- **Diretório descentralizado via Nostr:** registro de `@username` e convites criptografados por palavra-chave agora usam relays Nostr (NIP-78 / Schnorr), eliminando o servidor centralizado.
- **Captura nativa:** mantida a captura zero-copy em GPU no Windows (`d3d11screencapturesrc` com WGC/DXGI) e `pipewiresrc`/`ximagesrc` no Linux.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.21.6

- **Correção definitiva do vídeo "derretendo" após perda de pacotes:** adicionada emissão periódica garantida de quadros-chave (IDR com SPS/PPS) a cada 4 segundos (ou a cada 2 segundos quando há perda de pacotes), corrigindo drivers de GPU no Windows (`amfh264enc` / `mfh264enc`) que ignoravam `gop-size` em modo `low-latency` e ficavam minutos sem enviar nenhum quadro-chave.
- **Recuperação automática no receptor:** o receptor agora solicita quadro-chave automaticamente quando detecta perda de pacotes (>= 2%), não apenas quando o vídeo zera os quadros.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.21.5

- **Correção definitiva de "Carregando imagem" e vídeo em PowerPoint (H.264):** desativado `cabac` no codificador H.264 por GPU no Windows (`amfh264enc` / `mfh264enc`) para manter compatibilidade com qualquer receptor, e ativada a decodificação H.264 por GPU (`d3d11h264dec`) no Windows (e `avdec_h264` antes de `openh264dec` no Linux), eliminando descartes de quadros em Main/High Profile e reduzindo o uso de CPU ao assistir.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.21.4

- **Ignorar áudio do Discord:** nova opção em **Configurações → Áudio** (ativa por padrão) que exclui automaticamente o som do Discord/Vesktop ao transmitir o áudio do sistema inteiro no Windows, evitando retorno em chamadas.
- **Conexão de relay mais confiável:** corrigida a causa raiz do aviso *Relay indisponível* com um resolvedor DNS híbrido (DNS nativo do sistema em paralelo com fallback público concorrente) para salas e mensagens diretas, além de sondagem de diagnóstico caso o relay falhe.
- **Relatórios de erro em tabela:** os relatos enviados passam a organizar os dados técnicos do sistema em tabela e destacar avisos/erros recentes, além de agrupar adaptadores de vídeo repetidos.
- **Informações da versão no menu principal:** novo botão **i** ao lado de **Configurações** com versão atual, verificação manual de atualizações e acesso rápido a **O que há de novo**.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.21.3

- **Aceleração de vídeo por GPU (Windows):** corrigida a negociação de H.264 em placas AMD/Windows (`amfh264enc` / `mfh264enc`) que fazia a transmissão cair para VP8 na CPU.
- **Feedback ao copiar convite:** o botão de convite agora só confirma a cópia quando a rota está pronta, e avisos de sala/relay são exibidos diretamente dentro da sala.
- **O que há de novo:** resumo atualizado exibido automaticamente após atualizar o aplicativo.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.21.2

- **Atualização automática:** o Janjinha verifica novas releases no GitHub e atualiza automaticamente no **Windows** (instalação silenciosa) e no **Linux AppImage** (substituição atômica com verificação SHA-256).
- **Volume salvo por pessoa:** o volume e o mudo ajustados em cada transmissão ficam salvos entre sessões.
- **Estabilidade de vídeo, áudio e salas:** correções para tela preta em perda de pacotes, áudio picotando, crash ao redimensionar janela/PiP e queda da sala quando a janela fica minimizada.
- **Convites e interface:** botão esquerdo agora copia a palavra-chave curta (botão direito copia o link completo), limpeza automática de logs antigos, alinhamento do gorro de Natal, novos desafios diários/semanais com badge de desafios e ajustes visuais no Mercadinho e no editor de perfil.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.

## Janjinha 0.21.1

- Escolha entre **Estilo Janjinha**, **Estilo Mac** e **Padrão do sistema** em **Configurações → Interface**. Os três estilos aparecem na barra desenhada pelo aplicativo.
- **Amigos**, saldo e mercadinho agora ficam no canto inferior direito. Abra **Configurações** no canto inferior esquerdo da tela inicial.
- **Arquivos da sala** permite transferências P2P entre participantes. As conversas individuais continuam em Amigos. As transferências incluem aceite, recusa, progresso, cancelamento e verificação BLAKE3.
- O tempo de transmissão exige pelo menos um espectador conectado. O tempo de audiência conta enquanto chegam quadros. O armazenamento local de atividade e recompensas tem verificação de integridade.
- Contas **@username** assinadas e convites por palavra-chave de 15 minutos usam o Worker do diretório configurado no app. O link completo, o código de amigo e as salas recentes continuam disponíveis, inclusive em LAN.

Pacotes para **Windows x64** e **Linux x86_64**, código-fonte e somas SHA-256 nos anexos.
