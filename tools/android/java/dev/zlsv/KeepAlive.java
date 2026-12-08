package dev.zlsv;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.os.Build;
import android.os.IBinder;

/**
 * Keeps Schat connected while the app is in the background or closed: a foreground service
 * (with its required ongoing notification). The connection itself lives in the Rust core
 * (libzl_app.so); if Android killed the process and restarts this sticky service, it loads the
 * library and starts the connection without any UI.
 */
public class KeepAlive extends Service {
    static {
        try {
            System.loadLibrary("zl_app");
        } catch (Throwable t) {
            // The activity loads it too; nothing else to do here.
        }
    }

    private static native void nativeStart(Context context);

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        try {
            NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
            NotificationChannel ch = new NotificationChannel("service", "Chạy nền", NotificationManager.IMPORTANCE_MIN);
            ch.setShowBadge(false);
            nm.createNotificationChannel(ch);
            Intent launch = getPackageManager().getLaunchIntentForPackage(getPackageName());
            PendingIntent pi = PendingIntent.getActivity(this, 0, launch,
                    PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
            Notification n = new Notification.Builder(this, "service")
                    .setSmallIcon(android.R.drawable.sym_action_chat)
                    .setContentTitle("Schat đang chạy nền")
                    .setContentText("Giữ kết nối để nhận tin nhắn")
                    .setContentIntent(pi)
                    .setOngoing(true)
                    .build();
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(1001, n, 1 /* ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC */);
            } else {
                startForeground(1001, n);
            }
        } catch (Throwable t) {
            // Not allowed to go foreground right now (e.g. started from the background):
            // keep running as a plain service while the process lives.
        }
        try {
            nativeStart(getApplicationContext());
        } catch (Throwable t) {
            // Library not loadable: the activity runs the connection instead.
        }
        return START_STICKY;
    }
}
