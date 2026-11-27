"use strict";

const stage = document.querySelector("#stage");
const status = document.querySelector("#status");
const activate = document.querySelector("#activate");
const volume = document.querySelector("#volume");
const mute = document.querySelector("#mute");
let enabled = false;
let muted = false;
let player = null;
let source = null;
let state = null;
let youtubeApi;
let loading = false;
let playerError = false;

function youtube() {
    youtubeApi ??= new Promise((resolve, reject) => {
        window.onYouTubeIframeAPIReady = () => resolve(window.YT);
        const script = document.createElement("script");
        script.src = "https://www.youtube.com/iframe_api";
        script.onerror = () => reject(new Error("Não foi possível carregar o player do YouTube."));
        document.head.append(script);
    });
    return youtubeApi;
}

function setVolume() {
    if (!player) return;
    player.volume(muted ? 0 : Number(volume.value));
}

function setSource(next) {
    player?.close();
    player = null;
    source = next;
    playerError = false;
    stage.replaceChildren();
    if (!next) return;

    if (next.source.kind === "direct") {
        const video = document.createElement("video");
        video.src = next.source.value;
        video.preload = "metadata";
        video.playsInline = true;
        video.addEventListener("loadedmetadata", synchronize);
        video.addEventListener("error", () => {
            playerError = true;
            status.textContent = "O navegador não conseguiu abrir o link direto. Confira o formato e o acesso ao arquivo.";
        });
        stage.append(video);
        player = {
            close() { video.pause(); video.removeAttribute("src"); video.load(); },
            ready: () => video.readyState >= 1,
            time: () => video.currentTime,
            duration: () => video.duration,
            seek: seconds => { video.currentTime = seconds; },
            rate: value => { video.playbackRate = value; },
            play: () => {
                if (video.paused) video.play().catch(() => { activate.hidden = false; });
            },
            pause: () => video.pause(),
            volume: value => { video.volume = value / 100; },
        };
        setVolume();
        return;
    }

    const target = document.createElement("div");
    stage.append(target);
    youtube().then(YT => {
        if (source !== next) return;
        const iframe = document.createElement("iframe");
        const params = new URLSearchParams({
            enablejsapi: "1", controls: "0", disablekb: "1", playsinline: "1",
            origin: location.origin, rel: "0",
        });
        iframe.src = "https://www.youtube.com/embed/" + encodeURIComponent(next.source.value) + "?" + params;
        iframe.title = "YouTube";
        iframe.allow = "autoplay; encrypted-media; fullscreen";
        iframe.allowFullscreen = true;
        target.replaceWith(iframe);
        const instance = new YT.Player(iframe, {
            events: {
                onReady() {
                    if (source !== next) return;
                    player = {
                        close: () => instance.destroy(),
                        ready: () => true,
                        time: () => instance.getCurrentTime(),
                        duration: () => instance.getDuration(),
                        seek: value => instance.seekTo(value, true),
                        rate: value => {
                            if (instance.getPlaybackRate() !== value) instance.setPlaybackRate(value);
                        },
                        play: () => {
                            const current = instance.getPlayerState();
                            if (current !== YT.PlayerState.PLAYING && current !== YT.PlayerState.BUFFERING) {
                                instance.playVideo();
                            }
                        },
                        pause: () => instance.pauseVideo(),
                        volume: value => instance.setVolume(value),
                    };
                    setVolume();
                    synchronize();
                },
                onAutoplayBlocked() { activate.hidden = false; },
                onError() {
                    if (source !== next) return;
                    playerError = true;
                    status.textContent = "Este vídeo não está disponível para reprodução incorporada pelo YouTube.";
                },
            },
        });
    }).catch(error => {
        if (source !== next) return;
        playerError = true;
        status.textContent = error.message;
    });
}

function synchronize() {
    if (!state || !player?.ready() || playerError) return;
    const length = player.duration();
    const target = Number.isFinite(length) && length > 0 ? Math.min(state.position, length) : state.position;
    if (Math.abs(player.time() - target) > (state.playing ? 1.1 : 0.25)) player.seek(target);
    player.rate(state.rate);
    if (state.playing && enabled && !(Number.isFinite(length) && length > 0 && target >= length)) {
        player.play();
    } else {
        player.pause();
    }
}

async function update() {
    if (loading) return;
    loading = true;
    try {
        const response = await fetch("state", { cache: "no-store", signal: AbortSignal.timeout(3000) });
        if (!response.ok) throw new Error("A sala está indisponível.");
        state = await response.json();
        if (state?.id !== source?.id) setSource(state);
        if (!playerError) status.textContent = state ? (state.playing ? "Reprodução sincronizada com a sala." : "Pausado na sala.") : "Nenhum vídeo na sala.";
        synchronize();
    } catch {
        state = null;
        player?.pause();
        status.textContent = "Conexão com o Janjinha indisponível.";
    } finally {
        loading = false;
    }
}

activate.addEventListener("click", () => {
    enabled = true;
    activate.hidden = true;
    synchronize();
});
volume.addEventListener("input", setVolume);
mute.addEventListener("click", () => {
    muted = !muted;
    mute.textContent = muted ? "Reativar som" : "Mutar";
    mute.setAttribute("aria-pressed", String(muted));
    setVolume();
});
setInterval(update, 700);
update();
