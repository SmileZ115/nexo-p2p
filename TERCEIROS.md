# Componentes de terceiros

O pacote portátil usa as DLLs e os plugins da distribuição oficial GStreamer 1.26.11 para Windows MinGW x86-64. O pacote inclui os componentes usados pelo app e remove símbolos de depuração. As DLLs são vinculadas dinamicamente.

- Distribuição original e seus hashes. [Runtime MinGW do GStreamer 1.26.11](https://gstreamer.freedesktop.org/data/pkg/windows/1.26.11/mingw/)
- Código-fonte do GStreamer e seus plugins, licenciados sob a LGPL na distribuição usada. [GStreamer 1.26.11](https://gitlab.freedesktop.org/gstreamer/gstreamer/-/tree/1.26.11)
- Receitas, versões, patches e instruções usados para construir as dependências do runtime. [Cerbero 1.26.11](https://gitlab.freedesktop.org/gstreamer/cerbero/-/tree/1.26.11)
- GLib 2.80.5, proxy-libintl 0.4 e libnice 0.1.22. [GLib](https://download.gnome.org/sources/glib/2.80/) · [proxy-libintl](https://github.com/frida/proxy-libintl/tree/0.4) · [libnice](https://nice.freedesktop.org/releases/libnice-0.1.22.tar.gz)
- Opus 1.5.2, libvpx 1.14.1, libSRTP 2.6.0 e ORC 0.4.41. [Opus](https://github.com/xiph/opus/tree/v1.5.2) · [libvpx](https://github.com/webmproject/libvpx/tree/v1.14.1) · [libSRTP](https://github.com/cisco/libsrtp/tree/v2.6.0) · [ORC](https://gitlab.freedesktop.org/gstreamer/orc/-/tree/0.4.41)
- OpenSSL 3.5.0, PCRE2 10.42, libffi e zlib 1.3.1. [OpenSSL](https://github.com/openssl/openssl/tree/openssl-3.5.0) · [PCRE2](https://github.com/PCRE2Project/pcre2/tree/pcre2-10.42) · [libffi](https://gitlab.freedesktop.org/gstreamer/meson-ports/libffi/-/tree/meson-3.2.9999.3) · [zlib](https://zlib.net/fossils/)
- Runtime do GCC 14.2.0 e winpthreads do MinGW-w64 12.0.0. [GCC](https://gcc.gnu.org/releases.html) · [Exceção do runtime do GCC](https://www.gnu.org/licenses/gcc-exception-3.1.html) · [MinGW-w64](https://github.com/mingw-w64/mingw-w64/tree/v12.0.0/mingw-w64-libraries/winpthreads)

O arquivo `Cargo.lock` registra as dependências Rust. O pacote portátil inclui os avisos disponíveis das bibliotecas em `Licencas/`.

## AppImage Linux

O AppImage utiliza os componentes GStreamer 1.22 e dependências publicadas para Debian 12. Os arquivos de copyright dos pacotes do runtime ficam em `usr/share/nexo-p2p/Licencas/` dentro do AppImage. O lançador é o runtime AppImage Type 2. [Pacotes-fonte Debian](https://sources.debian.org/) · [Runtime AppImage](https://github.com/AppImage/type2-runtime)
