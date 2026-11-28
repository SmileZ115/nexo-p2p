package io.github.smilez115.janjinha;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.IBinder;
import android.os.ResultReceiver;

public final class ProjectionService extends Service {
    @Override public IBinder onBind(Intent intent) {
        return null;
    }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent == null || "stop".equals(intent.getAction())) {
            sendBroadcast(new Intent(MainActivity.STOP_CAPTURE).setPackage(getPackageName()));
            stopSelf();
            return START_NOT_STICKY;
        }
        ResultReceiver ready = intent.getParcelableExtra("ready");
        NotificationManager manager = getSystemService(NotificationManager.class);
        manager.createNotificationChannel(new NotificationChannel("capture", "Transmissão", NotificationManager.IMPORTANCE_LOW));
        int pendingFlags = PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT;
        PendingIntent open = PendingIntent.getActivity(this, 1, new Intent(this, MainActivity.class)
                .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP), pendingFlags);
        PendingIntent stop = PendingIntent.getService(this, 2, new Intent(this, ProjectionService.class)
                .setAction("stop"), pendingFlags);
        Notification notification = new Notification.Builder(this, "capture")
                .setSmallIcon(R.drawable.ic_janjinha)
                .setContentTitle("O Janjinha está compartilhando sua tela")
                .setContentIntent(open).setOngoing(true)
                .addAction(new Notification.Action.Builder(null, "Parar", stop).build()).build();
        int type = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION;
        if (intent.getBooleanExtra("microphone", false) && android.os.Build.VERSION.SDK_INT >= 30) {
            type |= ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE;
        }
        try {
            startForeground(17, notification, type);
            if (ready != null) ready.send(1, null);
        } catch (RuntimeException error) {
            android.util.Log.w("Janjinha", "Falha ao iniciar serviço de captura", error);
            if (ready != null) ready.send(0, null);
            stopSelf();
        }
        return START_NOT_STICKY;
    }
}
