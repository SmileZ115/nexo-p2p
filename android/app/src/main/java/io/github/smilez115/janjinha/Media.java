package io.github.smilez115.janjinha;

import android.content.Context;
import android.content.Intent;
import android.media.projection.MediaProjection;
import android.os.Handler;
import android.os.Looper;

import org.webrtc.AudioSource;
import org.webrtc.AudioTrack;
import org.webrtc.DataChannel;
import org.webrtc.DefaultVideoDecoderFactory;
import org.webrtc.DefaultVideoEncoderFactory;
import org.webrtc.EglBase;
import org.webrtc.IceCandidate;
import org.webrtc.MediaConstraints;
import org.webrtc.MediaStream;
import org.webrtc.MediaStreamTrack;
import org.webrtc.RtpCapabilities;
import org.webrtc.RtpTransceiver;
import org.webrtc.PeerConnection;
import org.webrtc.PeerConnectionFactory;
import org.webrtc.RtpReceiver;
import org.webrtc.ScreenCapturerAndroid;
import org.webrtc.SdpObserver;
import org.webrtc.SessionDescription;
import org.webrtc.SurfaceTextureHelper;
import org.webrtc.SurfaceViewRenderer;
import org.webrtc.VideoSource;
import org.webrtc.VideoTrack;
import org.webrtc.RendererCommon;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

final class Media {
    interface Events {
        void description(Peer peer, SessionDescription description);
        void connected(Peer peer);
        void failed(Peer peer, String message);
    }

    private final Handler main = new Handler(Looper.getMainLooper());
    private final Context context;
    private final EglBase egl;
    private final PeerConnectionFactory factory;
    private VideoSource videoSource;
    private VideoTrack screen;
    private AudioSource audioSource;
    private AudioTrack microphone;
    private ScreenCapturerAndroid capturer;
    private SurfaceTextureHelper helper;
    private int captureWidth;
    private int captureHeight;

    Media(Context context) {
        this.context = context.getApplicationContext();
        PeerConnectionFactory.initialize(PeerConnectionFactory.InitializationOptions
                .builder(this.context).createInitializationOptions());
        EglBase createdEgl = EglBase.create();
        try {
            factory = PeerConnectionFactory.builder()
                    .setVideoDecoderFactory(new DefaultVideoDecoderFactory(createdEgl.getEglBaseContext()))
                    .setVideoEncoderFactory(new DefaultVideoEncoderFactory(createdEgl.getEglBaseContext(), true, true))
                    .createPeerConnectionFactory();
        } catch (RuntimeException error) {
            createdEgl.release();
            throw error;
        }
        egl = createdEgl;
    }

    void startScreen(Intent permission, boolean audio, int width, int height, Runnable revoked) {
        try {
            capturer = new ScreenCapturerAndroid(permission, new MediaProjection.Callback() {
                @Override public void onStop() {
                    main.post(revoked);
                }
                @Override public void onCapturedContentResize(int width, int height) {
                    main.post(() -> resizeScreen(width, height));
                }
            });
            helper = SurfaceTextureHelper.create("JanjinhaCapture", egl.getEglBaseContext());
            if (helper == null) throw new IllegalStateException("O Android não abriu o contexto de vídeo.");
            videoSource = factory.createVideoSource(true);
            videoSource.adaptOutputFormat(width, height, 30);
            capturer.initialize(helper, context, videoSource.getCapturerObserver());
            captureWidth = width;
            captureHeight = height;
            capturer.startCapture(width, height, 30);
            screen = factory.createVideoTrack("janjinha-screen", videoSource);
            if (audio) {
                audioSource = factory.createAudioSource(new MediaConstraints());
                microphone = factory.createAudioTrack("janjinha-microphone", audioSource);
            }
        } catch (RuntimeException error) {
            stopScreen();
            throw error;
        }
    }

    private void resizeScreen(int width, int height) {
        if (capturer == null || videoSource == null || width < 2 || height < 2) return;
        float ratio = Math.min(1.0f, 1920.0f / Math.max(width, height));
        width = Math.max(2, ((int) (width * ratio)) & ~1);
        height = Math.max(2, ((int) (height * ratio)) & ~1);
        if (captureWidth == width && captureHeight == height) return;
        try {
            capturer.changeCaptureFormat(width, height, 30);
            videoSource.adaptOutputFormat(width, height, 30);
            captureWidth = width;
            captureHeight = height;
        } catch (RuntimeException error) {
            android.util.Log.w("Janjinha", "Falha ao redimensionar projeção", error);
        }
    }

    void stopScreen() {
        if (capturer != null) {
            try {
                capturer.stopCapture();
            } catch (RuntimeException error) {
                android.util.Log.w("Janjinha", "Falha ao encerrar projeção", error);
            } finally {
                capturer.dispose();
                capturer = null;
            }
        }
        if (screen != null) { screen.dispose(); screen = null; }
        if (microphone != null) { microphone.dispose(); microphone = null; }
        if (videoSource != null) { videoSource.dispose(); videoSource = null; }
        if (audioSource != null) { audioSource.dispose(); audioSource = null; }
        if (helper != null) { helper.dispose(); helper = null; }
    }

    void release() {
        stopScreen();
        factory.dispose();
        egl.release();
    }

    Peer peer(boolean sending, boolean lan, SurfaceViewRenderer renderer, Events events) {
        return new Peer(sending, lan, renderer, events);
    }

    final class Peer implements PeerConnection.Observer {
        private final boolean sending;
        private final PeerConnection connection;
        private final SurfaceViewRenderer renderer;
        private final Events events;
        private VideoTrack video;
        private AudioTrack sound;
        private boolean muted;
        private boolean closed;
        private boolean localReady;
        private boolean descriptionSent;
        private boolean notifiedConnection;
        private final Runnable gatherDeadline = () -> sendDescription(true);
        private final Runnable connectDeadline = () -> fail("A conexão de mídia expirou.");

        Peer(boolean sending, boolean lan, SurfaceViewRenderer renderer, Events events) {
            this.sending = sending;
            this.renderer = renderer;
            this.events = events;
            List<PeerConnection.IceServer> servers = lan ? Collections.emptyList() : Collections.singletonList(
                    PeerConnection.IceServer.builder("stun:stun.l.google.com:19302").createIceServer());
            PeerConnection.RTCConfiguration config = new PeerConnection.RTCConfiguration(servers);
            config.sdpSemantics = PeerConnection.SdpSemantics.UNIFIED_PLAN;
            connection = factory.createPeerConnection(config, this);
            if (connection == null) throw new IllegalStateException("O WebRTC não abriu a conexão.");
            if (renderer != null) {
                renderer.init(egl.getEglBaseContext(), null);
                renderer.setScalingType(RendererCommon.ScalingType.SCALE_ASPECT_FIT);
                renderer.setEnableHardwareScaler(false);
            }
            if (sending) {
                if (screen == null) {
                    connection.dispose();
                    throw new IllegalStateException("A tela já parou de transmitir.");
                }
                List<String> streamIds = Collections.singletonList("janjinha-stream");
                RtpTransceiver.RtpTransceiverInit sendOnly = new RtpTransceiver.RtpTransceiverInit(
                        RtpTransceiver.RtpTransceiverDirection.SEND_ONLY, streamIds);
                RtpTransceiver transceiver = connection.addTransceiver(screen, sendOnly);
                List<RtpCapabilities.CodecCapability> vp8 = new ArrayList<>();
                for (RtpCapabilities.CodecCapability codec : factory
                        .getRtpSenderCapabilities(MediaStreamTrack.MediaType.MEDIA_TYPE_VIDEO).codecs) {
                    if ("VP8".equalsIgnoreCase(codec.name)) vp8.add(codec);
                }
                if (!vp8.isEmpty()) transceiver.setCodecPreferences(vp8);
                if (microphone != null) connection.addTransceiver(microphone, sendOnly);
            }
            main.postDelayed(connectDeadline, 28_000);
        }

        void createOffer() {
            connection.createOffer(new Observer() {
                @Override public void onCreateSuccess(SessionDescription description) {
                    main.post(() -> setLocal(description));
                }
                @Override void failed(String error) { failAsync("Falha ao criar a oferta WebRTC.", error); }
            }, new MediaConstraints());
        }

        void remote(SessionDescription.Type type, String sdp) {
            connection.setRemoteDescription(new Observer() {
                @Override public void onSetSuccess() {
                    if (type == SessionDescription.Type.OFFER) main.post(() -> {
                        if (!closed) connection.createAnswer(new Observer() {
                            @Override public void onCreateSuccess(SessionDescription description) {
                                main.post(() -> setLocal(description));
                            }
                            @Override void failed(String error) { failAsync("Falha ao criar a resposta WebRTC.", error); }
                        }, new MediaConstraints());
                    });
                }
                @Override void failed(String error) { failAsync("Descrição de mídia incompatível.", error); }
            }, new SessionDescription(type, sdp));
        }

        private void setLocal(SessionDescription description) {
            if (closed) return;
            connection.setLocalDescription(new Observer() {
                @Override public void onSetSuccess() {
                    main.post(() -> {
                        if (closed) return;
                        localReady = true;
                        main.postDelayed(gatherDeadline, 7_000);
                        sendDescription(false);
                    });
                }
                @Override void failed(String error) { failAsync("Falha ao preparar a conexão de mídia.", error); }
            }, description);
        }

        private void sendDescription(boolean deadline) {
            if (closed || descriptionSent || !localReady) return;
            if (!deadline && connection.iceGatheringState() != PeerConnection.IceGatheringState.COMPLETE) return;
            SessionDescription description = connection.getLocalDescription();
            if (description == null || !description.description.contains("a=candidate:")) {
                if (deadline) fail("O WebRTC não encontrou uma rota de mídia.");
                return;
            }
            descriptionSent = true;
            main.removeCallbacks(gatherDeadline);
            events.description(this, description);
        }

        void mute(boolean mute) {
            muted = mute;
            if (sound != null) sound.setEnabled(!muted);
        }

        private void failAsync(String title, String detail) {
            android.util.Log.w("Janjinha", title + " " + detail);
            main.post(() -> fail(title));
        }

        private void fail(String message) {
            if (!closed) events.failed(this, message);
        }

        void close() {
            if (closed) return;
            closed = true;
            main.removeCallbacks(gatherDeadline);
            main.removeCallbacks(connectDeadline);
            if (video != null && renderer != null) video.removeSink(renderer);
            connection.dispose();
            if (renderer != null) renderer.release();
        }

        @Override public void onConnectionChange(PeerConnection.PeerConnectionState state) {
            main.post(() -> {
                if (closed) return;
                if (state == PeerConnection.PeerConnectionState.CONNECTED) {
                    main.removeCallbacks(connectDeadline);
                    if (!notifiedConnection) {
                        notifiedConnection = true;
                        events.connected(this);
                    }
                } else if (state == PeerConnection.PeerConnectionState.FAILED) {
                    fail("Não foi possível estabelecer a conexão de mídia.");
                } else if (state == PeerConnection.PeerConnectionState.DISCONNECTED && notifiedConnection) {
                    main.removeCallbacks(connectDeadline);
                    main.postDelayed(connectDeadline, 15_000);
                }
            });
        }

        @Override public void onAddTrack(RtpReceiver receiver, MediaStream[] mediaStreams) {
            if (sending) return;
            MediaStreamTrack track = receiver.track();
            main.post(() -> {
                if (closed) return;
                if (track instanceof VideoTrack && renderer != null) {
                    if (video != null) video.removeSink(renderer);
                    video = (VideoTrack) track;
                    video.addSink(renderer);
                } else if (track instanceof AudioTrack) {
                    sound = (AudioTrack) track;
                    sound.setEnabled(!muted);
                }
            });
        }

        @Override public void onIceGatheringChange(PeerConnection.IceGatheringState state) {
            if (state == PeerConnection.IceGatheringState.COMPLETE) main.post(() -> sendDescription(false));
        }

        @Override public void onSignalingChange(PeerConnection.SignalingState state) {}
        @Override public void onIceConnectionChange(PeerConnection.IceConnectionState state) {}
        @Override public void onIceConnectionReceivingChange(boolean receiving) {}
        @Override public void onIceCandidate(IceCandidate candidate) {}
        @Override public void onIceCandidatesRemoved(IceCandidate[] candidates) {}
        @Override public void onAddStream(MediaStream stream) {}
        @Override public void onRemoveStream(MediaStream stream) {}
        @Override public void onDataChannel(DataChannel channel) {}
        @Override public void onRenegotiationNeeded() {}
    }

    private abstract static class Observer implements SdpObserver {
        abstract void failed(String error);
        @Override public void onCreateSuccess(SessionDescription sdp) {}
        @Override public void onSetSuccess() {}
        @Override public void onCreateFailure(String error) { failed(error); }
        @Override public void onSetFailure(String error) { failed(error); }
    }
}
