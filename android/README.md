# Janjinha para Android

O APK da versão inicial roda em Android 10 ou mais recente, em aparelhos ARM64. O aplicativo nativo cria salas, entra por convite, lista as transmissões, reproduz vídeo e áudio e compartilha uma tela com microfone opcional. É possível transmitir e assistir na mesma sala. A interface mostra uma transmissão recebida de cada vez, com tela cheia e PiP em aparelhos que suportam o recurso.

O código de convites e salas é compartilhado com o desktop por meio de uma biblioteca em Rust. A camada Android usa WebRTC nativo. A mídia usa a conexão direta e STUN. A versão inicial captura a tela e o microfone. A captura do áudio interno, as câmeras e a edição completa do perfil ainda estão disponíveis apenas no desktop.

## Compilar em Linux x86-64

Use o Rust indicado em `native/Cargo.toml`, JDK 21, Android Platform 35, Build Tools 35.0.0, NDK r27c e os utilitários `curl`, `unzip` e `zip`. Configure `ANDROID_PLATFORM`, `ANDROID_BUILD_TOOLS` e `ANDROID_NDK_HOME` com os diretórios instalados. Configure `JANJINHA_ANDROID_KEYSTORE`, `JANJINHA_ANDROID_KEY_ALIAS` e `JANJINHA_ANDROID_KEY_PASSWORD` para uma chave de assinatura própria. Reuse a mesma chave ao assinar atualizações para o mesmo aplicativo.

```sh
rustup target add aarch64-linux-android
./android/build.sh /caminho/Janjinha-Android-arm64.apk
```

O script valida o SHA-256 da biblioteca WebRTC, empacota o APK e verifica sua assinatura e seu alinhamento. Os erros de sala, negociação de mídia e captura são registrados no Logcat com a tag `Janjinha`.
