package io.github.smilez115.janjinha;

import android.Manifest;
import android.app.Activity;
import android.app.AlertDialog;
import android.app.PictureInPictureParams;
import android.content.BroadcastReceiver;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.media.projection.MediaProjectionManager;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.ResultReceiver;
import android.util.DisplayMetrics;
import android.util.Rational;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

import org.json.JSONArray;
import org.json.JSONObject;
import org.webrtc.SessionDescription;
import org.webrtc.SurfaceViewRenderer;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.Map;
import java.util.Objects;
import java.util.UUID;

public final class MainActivity extends Activity implements Media.Events {
    static final String STOP_CAPTURE = "io.github.smilez115.janjinha.STOP_CAPTURE";
    private static final int PROJECTION = 31;
    private static final int MICROPHONE = 32;
    private static final int BACKGROUND = 0xff1e1e2e;
    private static final int PANEL = 0xff313244;
    private static final int TEXT = 0xffcdd6f4;
    private static final int ACCENT = 0xffcba6f7;
    private static final int MAX_VIEWERS = 8;

    private final Handler main = new Handler(Looper.getMainLooper());
    private final Map<String, Session> viewers = new HashMap<>();
    private final Runnable poller = new Runnable() {
        @Override public void run() {
            if (opening || !roomId.isEmpty()) poll();
            main.postDelayed(this, 140);
        }
    };
    private final BroadcastReceiver stopReceiver = new BroadcastReceiver() {
        @Override public void onReceive(Context context, Intent intent) { stopSharing(); }
    };
    private LinearLayout root;
    private LinearLayout controls;
    private LinearLayout catalogue;
    private LinearLayout player;
    private FrameLayout videoSurface;

    private LinearLayout playerControls;
    private Button fullScreenButton;
    private boolean fullScreen;
    private boolean inPip;
    private boolean leaving;
    private final Runnable hidePlayerControls = () -> {
        if (fullScreen && playerControls != null) playerControls.setVisibility(View.GONE);
    };
    private TextView status;
    private Button share;
    private EditText nick;
    private EditText invite;
    private boolean opening;
    private boolean microphoneRequested;
    private boolean projectionPending;
    private int generation;
    private String roomId = "";
    private String roomTitle = "";
    private String streamId;
    private boolean roomLan;
    private Media media;
    private Session watching;
    private JSONArray members = new JSONArray();

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        if (Build.VERSION.SDK_INT >= 33) {
            registerReceiver(stopReceiver, new IntentFilter(STOP_CAPTURE), Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(stopReceiver, new IntentFilter(STOP_CAPTURE),
                    "io.github.smilez115.janjinha.CONTROL_CAPTURE", null);
        }
        showHome(inviteFrom(getIntent()));
        main.post(poller);
    }

    @Override protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        String link = inviteFrom(intent);
        if (!link.isEmpty()) {
            if (!roomId.isEmpty() || opening) {
                new AlertDialog.Builder(this).setTitle("Entrar em outra sala?")
                        .setPositiveButton("Trocar de sala", (dialog, which) -> {
                            leave();
                            showHome(link);
                        }).setNegativeButton("Cancelar", null).show();
            } else {
                showHome(link);
            }
        }
    }

    private String inviteFrom(Intent intent) {
        return intent != null && Intent.ACTION_VIEW.equals(intent.getAction()) &&
                intent.getDataString() != null ? intent.getDataString() : "";
    }

    private void base() {
        root = vertical();
        root.setBackgroundColor(BACKGROUND);
        root.setPadding(dp(16), dp(16), dp(16), dp(16));
        root.setOnApplyWindowInsetsListener((view, insets) -> {
            if (fullScreen || inPip) view.setPadding(0, 0, 0, 0);
            else view.setPadding(dp(16) + insets.getSystemWindowInsetLeft(),
                    dp(16) + insets.getSystemWindowInsetTop(),
                    dp(16) + insets.getSystemWindowInsetRight(),
                    dp(16) + insets.getSystemWindowInsetBottom());
            return insets;
        });
        setContentView(root);
        root.requestApplyInsets();
    }

    private void showHome(String link) {
        base();
        LinearLayout home = vertical();
        home.setGravity(Gravity.CENTER_VERTICAL);
        root.addView(home, new LinearLayout.LayoutParams(-1, -1));
        TextView title = text("Janjinha", 32);
        title.setTypeface(null, Typeface.BOLD);
        home.addView(title);
        nick = input("Seu nick", 24);
        nick.setText(getPreferences(MODE_PRIVATE).getString("nick", ""));
        home.addView(nick);
        invite = input("Convite da sala", 8192);
        invite.setSingleLine(true);
        invite.setText(link);
        home.addView(invite);
        controls = vertical();
        home.addView(controls);
        controls.addView(button("Entrar na sala", true, () -> openRoom(invite.getText().toString().trim())));
        controls.addView(button("Criar sala", false, () -> openRoom(null)));
        controls.addView(button("Cancelar conexão", false, () -> {
            leave();
            showHome("");
        }));
        controls.getChildAt(2).setVisibility(View.GONE);
        status = text("", 15);
        home.addView(status);
    }

    private void openRoom(String link) {
        String name = nick.getText().toString().trim();
        if (name.isEmpty() || (link != null && link.isEmpty())) {
            status.setText(name.isEmpty() ? "Informe um nick." : "Cole o convite da sala.");
            return;
        }
        getPreferences(MODE_PRIVATE).edit().putString("nick", name).apply();
        JSONObject response = RoomNative.send("open", "nick", name, "invite", link);
        if (response.has("error")) {
            status.setText(response.optString("error"));
            return;
        }
        ((android.view.inputmethod.InputMethodManager) getSystemService(INPUT_METHOD_SERVICE))
                .hideSoftInputFromWindow(nick.getWindowToken(), 0);
        opening = true;
        controls.getChildAt(0).setEnabled(false);
        controls.getChildAt(1).setEnabled(false);
        controls.getChildAt(2).setVisibility(View.VISIBLE);
        status.setText("Conectando à sala…");
    }

    private void showRoom() {
        base();
        LinearLayout header = new LinearLayout(this);
        header.setGravity(Gravity.CENTER_VERTICAL);
        header.addView(button("‹", false, () -> confirmLeave(false)), new LinearLayout.LayoutParams(dp(48), dp(48)));
        TextView title = text(roomTitle, 21);
        title.setTypeface(null, Typeface.BOLD);
        title.setPadding(dp(10), 0, 0, 0);
        header.addView(title, new LinearLayout.LayoutParams(0, -2, 1));
        header.addView(button("Convite", false, this::shareInvite));
        root.addView(header);

        player = vertical();
        root.addView(player);
        status = text("", 14);
        status.setGravity(Gravity.CENTER_VERTICAL);
        root.addView(status, new LinearLayout.LayoutParams(-1, -2));
        ScrollView list = new ScrollView(this);
        catalogue = vertical();
        list.addView(catalogue);
        root.addView(list, new LinearLayout.LayoutParams(-1, 0, 1));
        share = button("Transmitir tela", true, this::sharingOptions);
        root.addView(share);
        drawCatalogue();
    }

    private void drawCatalogue() {
        catalogue.removeAllViews();
        int count = 0;
        for (int index = 0; index < members.length(); index++) {
            JSONObject member = members.optJSONObject(index);
            if (member == null || roomId.equals(member.optString("id"))) continue;
            JSONArray streams = member.optJSONArray("streams");
            if (streams == null) continue;
            for (int item = 0; item < streams.length(); item++) {
                JSONObject stream = streams.optJSONObject(item);
                if (stream == null) continue;
                String label = member.optString("nick") + "  ·  " + stream.optString("title");
                String owner = member.optString("id");
                String id = stream.optString("id");
                JSONObject profile = member.optJSONObject("profile");
                JSONObject tag = profile == null ? null : profile.optJSONObject("tag");
                if (tag != null) {
                    String tagLabel = (tag.optString("emote") + " " + tag.optString("text")).trim();
                    if (!tagLabel.isEmpty()) label += "  [" + tagLabel + "]";
                }
                if (watching != null && watching.owner.equals(owner) && watching.stream.equals(id)) {
                    catalogue.addView(text("Assistindo · " + label, 15));
                } else {
                    String caption = label;
                    catalogue.addView(button(label, false, () -> watch(owner, id, caption)));
                }
                count++;
            }
        }
        if (count == 0) {
            TextView empty = text(streamId == null ? "Nenhuma transmissão ao vivo." : "Sua transmissão está ao vivo.", 16);
            empty.setGravity(Gravity.CENTER);
            empty.setPadding(0, dp(28), 0, 0);
            catalogue.addView(empty);
        }
    }

    private void shareInvite() {
        JSONObject response = RoomNative.send("invite");
        if (report(response)) return;
        ClipboardManager clipboard = getSystemService(ClipboardManager.class);
        String link = response.optString("invite");
        clipboard.setPrimaryClip(ClipData.newPlainText("Convite do Janjinha", link));
        Toast.makeText(this, "Convite copiado", Toast.LENGTH_SHORT).show();
    }

    private void poll() {
        JSONObject response = RoomNative.send("poll");
        if (response.has("error")) {
            String error = response.optString("error");
            leave();
            showHome("");
            status.setText(error);
            return;
        }
        JSONArray events = response.optJSONArray("events");
        if (events == null) return;
        for (int index = 0; index < events.length(); index++) {
            JSONObject event = events.optJSONObject(index);
            if (event == null) continue;
            switch (event.optString("type")) {
                case "opened":
                    opening = false;
                    roomId = event.optString("id");
                    roomTitle = event.optString("title");
                    roomLan = event.optBoolean("lan");
                    showRoom();
                    break;
                case "state":
                    members = event.optJSONArray("members");
                    if (members == null) members = new JSONArray();
                    keepActiveSessions();
                    drawCatalogue();
                    break;
                case "offer": offer(event); break;
                case "answer": answer(event); break;
                case "peer": peerEvent(event.optString("from"), event.optJSONObject("message")); break;
                case "disconnected":
                    leave();
                    showHome("");
                    status.setText("A conexão com a sala foi encerrada.");
                    return;
            }
        }
    }

    private void keepActiveSessions() {
        if (watching != null && !exists(watching, true)) {
            stopWatching(false);
            status.setText("A transmissão foi encerrada.");
        }
        for (Session session : new ArrayList<>(viewers.values())) {
            if (!exists(session, false)) removeViewer(session);
        }
    }

    private boolean exists(Session session, boolean streamRequired) {
        for (int index = 0; index < members.length(); index++) {
            JSONObject member = members.optJSONObject(index);
            if (member == null || !session.owner.equals(member.optString("id"))) continue;
            if (!streamRequired) return true;
            JSONArray streams = member.optJSONArray("streams");
            if (streams == null) return false;
            for (int item = 0; item < streams.length(); item++) {
                JSONObject stream = streams.optJSONObject(item);
                if (stream != null && session.stream.equals(stream.optString("id"))) return true;
            }
        }
        return false;
    }

    private void watch(String owner, String id, String caption) {
        stopWatching(true);
        String request = UUID.randomUUID().toString();
        JSONObject response = RoomNative.send("watch", "peer", owner, "stream", id, "request", request);
        if (report(response)) return;
        watching = new Session(owner, id, request, false);
        Session pending = watching;
        status.setText("Conectando à transmissão…");
        player.removeAllViews();
        pending.renderer = new SurfaceViewRenderer(this);
        videoSurface = new FrameLayout(this);
        videoSurface.setBackgroundColor(android.graphics.Color.BLACK);
        videoSurface.addView(pending.renderer, new FrameLayout.LayoutParams(-1, -1));
        player.addView(videoSurface, new LinearLayout.LayoutParams(-1, videoHeight()));
        pending.renderer.setOnClickListener(view -> {
            if (fullScreen && !inPip) {
                playerControls.setVisibility(playerControls.getVisibility() == View.VISIBLE ? View.GONE : View.VISIBLE);
                schedulePlayerControls();
            }
        });
        playerControls = vertical();
        LinearLayout row = new LinearLayout(this);
        TextView title = text(caption, 14);
        title.setMaxLines(1);
        title.setEllipsize(android.text.TextUtils.TruncateAt.END);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.addView(title, new LinearLayout.LayoutParams(0, -2, 1));
        row.addView(button("Mutar", false, () -> {
            if (watching == pending && pending.peer != null) {
                pending.muted = !pending.muted;
                pending.peer.mute(pending.muted);
                ((Button) row.getChildAt(1)).setText(pending.muted ? "Com som" : "Mutar");
            }
        }));
        row.addView(button("Sair", false, () -> { stopWatching(true); status.setText(""); }));
        playerControls.addView(row);
        LinearLayout modes = new LinearLayout(this);
        modes.setGravity(Gravity.END);
        fullScreenButton = button("Tela cheia", false, () -> {
            fullScreen = !fullScreen;
            applyPlayerMode();
        });
        modes.addView(fullScreenButton);
        if (getPackageManager().hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)) {
            modes.addView(button("PiP", false, this::openPip));
        }
        playerControls.addView(modes);
        player.addView(playerControls);
        applyPlayerMode();
        drawCatalogue();
        main.postDelayed(() -> {
            if (watching == pending && pending.peer == null) {
                stopWatching(true);
                status.setText("A oferta de transmissão demorou para chegar.");
            }
        }, 18_000);
    }

    private void offer(JSONObject event) {
        Session pending = watching;
        if (pending == null || pending.peer != null || !pending.matches(event)) return;
        try {
            pending.signal = event.optString("id");
            pending.lan = event.optBoolean("lan");
            pending.peer = media().peer(false, pending.lan, pending.renderer, this);
            pending.peer.remote(SessionDescription.Type.OFFER, event.optString("sdp"));
        } catch (RuntimeException error) {
            log("Falha ao abrir transmissão", error);
            stopWatching(true);
            status.setText("Falha ao preparar a reprodução.");
        }
    }

    private void answer(JSONObject event) {
        Session session = viewers.get(event.optString("request"));
        if (session != null && session.matches(event) && session.signal.equals(event.optString("id"))) {
            session.peer.remote(SessionDescription.Type.ANSWER, event.optString("sdp"));
        }
    }

    private void peerEvent(String from, JSONObject message) {
        if (message == null) return;
        String request = message.optString("request");
        String stream = message.optString("stream");
        switch (message.optString("type")) {
            case "watch":
                if (!Objects.equals(streamId, stream) || streamId == null) return;
                if (viewers.containsKey(request)) return;
                if (viewers.size() >= MAX_VIEWERS) {
                    RoomNative.send("failed", "peer", from, "stream", stream, "request", request);
                    return;
                }
                Session session = new Session(from, stream, request, true);
                try {
                    session.signal = UUID.randomUUID().toString();
                    session.lan = roomLan;
                    session.peer = media().peer(true, session.lan, null, this);
                    viewers.put(request, session);
                    session.peer.createOffer();
                } catch (RuntimeException error) {
                    log("Falha ao abrir espectador", error);
                    removeViewer(session);
                    RoomNative.send("failed", "peer", from, "stream", stream, "request", request);
                }
                break;
            case "unwatch":
                Session existing = viewers.get(request);
                if (existing != null && existing.owner.equals(from) && existing.stream.equals(stream)) {
                    removeViewer(existing);
                }
                break;
            case "failed":
                if (watching != null && watching.owner.equals(from) && watching.request.equals(request)
                        && watching.stream.equals(stream)) {
                    stopWatching(false);
                    status.setText(message.optString("message", "Falha na transmissão."));
                } else {
                    Session failed = viewers.get(request);
                    if (failed != null && failed.owner.equals(from) && failed.stream.equals(stream)) {
                        removeViewer(failed);
                    }
                }
                break;
        }
    }

    private Media media() {
        if (media == null) media = new Media(this);
        return media;
    }

    @Override public void description(Media.Peer peer, SessionDescription description) {
        Session session = associated(peer);
        if (session == null) return;
        JSONObject response = RoomNative.send("description", "peer", session.owner, "stream", session.stream,
                "request", session.request, "id", session.signal, "kind", session.sending ? "offer" : "answer",
                "sdp", description.description, "lan", session.lan);
        if (response.has("error")) failed(peer, response.optString("error"));
    }

    @Override public void connected(Media.Peer peer) {
        if (watching != null && watching.peer == peer) status.setText("Ao vivo");
    }

    @Override public void failed(Media.Peer peer, String message) {
        Session session = associated(peer);
        if (session == null) return;
        if (session.sending) {
            RoomNative.send("failed", "peer", session.owner, "stream", session.stream, "request", session.request);
            removeViewer(session);
        } else {
            stopWatching(true);
            status.setText(message);
        }
    }

    private Session associated(Media.Peer peer) {
        if (watching != null && watching.peer == peer) return watching;
        for (Session session : viewers.values()) {
            if (session.peer == peer) return session;
        }
        return null;
    }

    private void removeViewer(Session session) {
        viewers.remove(session.request);
        if (session.peer != null) session.peer.close();
    }

    private void stopWatching(boolean notify) {
        if (watching != null) {
            if (notify) RoomNative.send("unwatch", "peer", watching.owner,
                    "stream", watching.stream, "request", watching.request);
            if (watching.peer != null) watching.peer.close();
            watching = null;
            fullScreen = false;
            applyPlayerMode();
            player.removeAllViews();
            playerControls = null;
            videoSurface = null;
            fullScreenButton = null;
            drawCatalogue();
        }
    }

    private void sharingOptions() {
        if (streamId != null) {
            stopSharing();
            return;
        }
        if (projectionPending) return;
        new AlertDialog.Builder(this).setTitle("Áudio da transmissão")
                .setItems(new String[]{"Sem áudio", "Microfone"}, (dialog, which) -> {
                    microphoneRequested = which == 1;
                    if (microphoneRequested && checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
                        requestPermissions(new String[]{Manifest.permission.RECORD_AUDIO}, MICROPHONE);
                    } else {
                        requestProjection();
                    }
                }).setNegativeButton("Cancelar", null).show();
    }

    @Override public void onRequestPermissionsResult(int request, String[] permissions, int[] grants) {
        super.onRequestPermissionsResult(request, permissions, grants);
        if (request != MICROPHONE || roomId.isEmpty()) return;
        if (grants.length > 0 && grants[0] == PackageManager.PERMISSION_GRANTED) requestProjection();
        else status.setText("Permissão de microfone recusada. Você ainda pode transmitir sem áudio.");
    }

    private void requestProjection() {
        projectionPending = true;
        MediaProjectionManager manager = getSystemService(MediaProjectionManager.class);
        startActivityForResult(manager.createScreenCaptureIntent(), PROJECTION);
    }

    @Override protected void onActivityResult(int request, int result, Intent permission) {
        super.onActivityResult(request, result, permission);
        if (request != PROJECTION) return;
        if (!projectionPending || result != RESULT_OK || permission == null || roomId.isEmpty()) {
            projectionPending = false;
            return;
        }
        final int started = generation;
        ResultReceiver ready = new ResultReceiver(main) {
            @Override protected void onReceiveResult(int code, Bundle result) {
                if (started != generation || roomId.isEmpty() || !projectionPending) return;
                projectionPending = false;
                if (code != 1) {
                    status.setText("O Android não iniciou o serviço de captura.");
                    return;
                }
                try {
                    DisplayMetrics metrics = new DisplayMetrics();
                    getWindowManager().getDefaultDisplay().getRealMetrics(metrics);
                    float ratio = Math.min(1.0f, 1920.0f / Math.max(metrics.widthPixels, metrics.heightPixels));
                    int width = Math.max(2, ((int) (metrics.widthPixels * ratio)) & ~1);
                    int height = Math.max(2, ((int) (metrics.heightPixels * ratio)) & ~1);
                    media().startScreen(permission, microphoneRequested, width, height, () -> {
                        if (started == generation && streamId != null) stopSharing();
                    });
                    streamId = UUID.randomUUID().toString();
                    if (report(RoomNative.send("publish", "stream",
                            RoomNative.object("id", streamId, "title", "Tela 1")))) {
                        stopSharing();
                        return;
                    }
                    share.setText("Parar transmissão");
                    drawCatalogue();
                } catch (RuntimeException error) {
                    log("Falha de captura", error);
                    stopSharing();
                    status.setText("O Android não conseguiu capturar a tela.");
                }
            }
        };
        try {
            Intent service = new Intent(this, ProjectionService.class);
            service.putExtra("microphone", microphoneRequested);
            service.putExtra("ready", ready);
            startForegroundService(service);
        } catch (RuntimeException error) {
            log("Falha de serviço de captura", error);
            projectionPending = false;
            status.setText("Não foi possível iniciar a captura.");
        }
    }

    private void stopSharing() {
        projectionPending = false;
        if (streamId != null && !roomId.isEmpty()) RoomNative.send("publish", "stream", JSONObject.NULL);
        streamId = null;
        for (Session session : new ArrayList<>(viewers.values())) removeViewer(session);
        if (media != null) media.stopScreen();
        stopService(new Intent(this, ProjectionService.class));
        if (share != null && !roomId.isEmpty()) {
            share.setText("Transmitir tela");
            drawCatalogue();
        }
    }

    private void leave() {
        generation++;
        stopWatching(true);
        stopSharing();
        RoomNative.send("close");
        opening = false;
        roomId = "";
        members = new JSONArray();
    }

    @Override protected void onDestroy() {
        main.removeCallbacksAndMessages(null);
        unregisterReceiver(stopReceiver);
        leave();
        if (media != null) {
            media.release();
            media = null;
        }
        super.onDestroy();
    }

    private void confirmLeave(boolean close) {
        if (leaving) return;
        leaving = true;
        new AlertDialog.Builder(this)
                .setMessage(close ? "Tem certeza de que deseja fechar o Janjinha?"
                        : "Tem certeza de que deseja sair da sala?")
                .setPositiveButton(close ? "Fechar" : "Sair", (dialog, which) -> {
                    if (close) finish();
                    else {
                        leave();
                        showHome("");
                    }
                })
                .setNegativeButton("Cancelar", null)
                .setOnDismissListener(dialog -> leaving = false)
                .show();
    }

    @Override public void onBackPressed() {
        if (fullScreen) {
            fullScreen = false;
            applyPlayerMode();
        } else {
            confirmLeave(!opening && roomId.isEmpty());
        }
    }

    private void openPip() {
        if (watching == null || watching.renderer == null || inPip) return;
        PictureInPictureParams.Builder params = new PictureInPictureParams.Builder()
                .setAspectRatio(new Rational(16, 9));
        android.graphics.Rect visible = new android.graphics.Rect();
        if (watching.renderer.getGlobalVisibleRect(visible)) params.setSourceRectHint(visible);
        try {
            if (!enterPictureInPictureMode(params.build())) status.setText("PiP indisponível neste momento.");
        } catch (IllegalStateException | IllegalArgumentException error) {
            status.setText("O Android não conseguiu abrir o modo PiP.");
        }
    }

    @Override public void onPictureInPictureModeChanged(boolean active, Configuration configuration) {
        super.onPictureInPictureModeChanged(active, configuration);
        inPip = active;
        applyPlayerMode();
    }

    @Override public void onConfigurationChanged(Configuration configuration) {
        super.onConfigurationChanged(configuration);
        applyPlayerMode();
    }

    private void applyPlayerMode() {
        if (root == null || player == null || player.getParent() != root) return;
        boolean large = fullScreen || inPip;
        root.setBackgroundColor(large ? android.graphics.Color.BLACK : BACKGROUND);
        if (large) root.setPadding(0, 0, 0, 0);
        for (int index = 0; index < root.getChildCount(); index++) {
            View child = root.getChildAt(index);
            if (child != player) child.setVisibility(large ? View.GONE : View.VISIBLE);
        }
        player.setLayoutParams(new LinearLayout.LayoutParams(-1, large ? 0 : -2, large ? 1 : 0));
        if (videoSurface != null) {
            videoSurface.setLayoutParams(new LinearLayout.LayoutParams(-1,
                    large ? 0 : videoHeight(), large ? 1 : 0));
        }
        if (playerControls != null && videoSurface != null) {
            ViewGroup parent = (ViewGroup) playerControls.getParent();
            ViewGroup destination = large ? videoSurface : player;
            if (parent != destination) {
                if (parent != null) parent.removeView(playerControls);
                if (large) videoSurface.addView(playerControls,
                        new FrameLayout.LayoutParams(-1, -2, Gravity.BOTTOM));
                else player.addView(playerControls, new LinearLayout.LayoutParams(-1, -2));
            }
            playerControls.setBackgroundColor(large ? 0xbb181825 : BACKGROUND);
            playerControls.setVisibility(inPip ? View.GONE : View.VISIBLE);
            schedulePlayerControls();
        }
        if (fullScreenButton != null) fullScreenButton.setText(fullScreen ? "Sair da tela cheia" : "Tela cheia");
        if (!inPip) {
            if (Build.VERSION.SDK_INT >= 30) {
                WindowInsetsController bars = getWindow().getInsetsController();
                if (bars != null) {
                    if (fullScreen) {
                        bars.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
                        bars.hide(WindowInsets.Type.systemBars());
                    } else bars.show(WindowInsets.Type.systemBars());
                }
            } else {
                getWindow().getDecorView().setSystemUiVisibility(fullScreen
                        ? View.SYSTEM_UI_FLAG_FULLSCREEN | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                          | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                        : 0);
            }
        }
        root.requestApplyInsets();
    }

    private void schedulePlayerControls() {
        main.removeCallbacks(hidePlayerControls);
        if (fullScreen && !inPip && playerControls != null && playerControls.getVisibility() == View.VISIBLE) {
            main.postDelayed(hidePlayerControls, 4_000);
        }
    }

    private int videoHeight() {
        return Math.min(getResources().getDisplayMetrics().widthPixels * 9 / 16,
                getResources().getDisplayMetrics().heightPixels / 2);
    }

    private boolean report(JSONObject response) {
        if (!response.has("error")) return false;
        status.setText(response.optString("error"));
        return true;
    }

    private static void log(String label, RuntimeException error) {
        android.util.Log.w("Janjinha", label, error);
    }

    private LinearLayout vertical() {
        LinearLayout layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        return layout;
    }

    private EditText input(String hint, int length) {
        EditText field = new EditText(this);
        field.setHint(hint);
        field.setSingleLine();
        field.setTextColor(TEXT);
        field.setFilters(new android.text.InputFilter[]{new android.text.InputFilter.LengthFilter(length)});
        return field;
    }

    private TextView text(String value, int size) {
        TextView label = new TextView(this);
        label.setTextColor(TEXT);
        label.setTextSize(size);
        label.setText(value);
        return label;
    }

    private Button button(String caption, boolean primary, Runnable action) {
        Button control = new Button(this);
        control.setAllCaps(false);
        control.setText(caption);
        control.setTextColor(primary ? BACKGROUND : TEXT);
        control.setMinHeight(dp(45));
        control.setMinimumHeight(dp(45));
        control.setPadding(dp(12), dp(6), dp(12), dp(6));
        GradientDrawable background = new GradientDrawable();
        background.setColor(primary ? ACCENT : PANEL);
        background.setCornerRadius(dp(9));
        control.setBackground(new android.graphics.drawable.RippleDrawable(
                android.content.res.ColorStateList.valueOf(0x33ffffff),
                new android.graphics.drawable.InsetDrawable(background, dp(3)), null));
        control.setOnClickListener(view -> action.run());
        return control;
    }

    private int dp(int value) {
        return Math.round(getResources().getDisplayMetrics().density * value);
    }

    private static final class Session {
        final String owner;
        final String stream;
        final String request;
        final boolean sending;
        String signal;
        boolean lan;
        boolean muted;
        Media.Peer peer;
        SurfaceViewRenderer renderer;

        Session(String owner, String stream, String request, boolean sending) {
            this.owner = owner;
            this.stream = stream;
            this.request = request;
            this.sending = sending;
        }

        boolean matches(JSONObject event) {
            return owner.equals(event.optString("from")) && stream.equals(event.optString("stream"))
                    && request.equals(event.optString("request"));
        }
    }
}
