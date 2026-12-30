/*
 * Copyright (c) Nodestone contributors
 * SPDX-License-Identifier: Apache-2.0
 */

package io.nodestone.sdk.android;

import android.annotation.SuppressLint;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;

import java.util.concurrent.atomic.AtomicReference;

/**
 * Optional foreground service that keeps the process alive while a seeded
 * torrent is being shared.
 *
 * <p>The service only holds the foreground state, a partial wake lock and,
 * when permitted, a Wi-Fi multicast lock for local peer discovery. It does not
 * create, own or stop a {@code NodestoneClient}; the host app starts seeding
 * through the normal client API before calling {@link #start(Context)}.
 *
 * <p>The host app must declare {@code FOREGROUND_SERVICE} and
 * {@code FOREGROUND_SERVICE_DATA_SYNC}, plus {@code POST_NOTIFICATIONS} on
 * Android 13+, {@code WAKE_LOCK}, and {@code CHANGE_WIFI_MULTICAST_STATE} for
 * discovery. Android 15 limits {@code dataSync} foreground services to six
 * hours in any twenty-four-hour window; when the limit is reached the system
 * stops the service through {@link #onTimeout(int)}, which ends background
 * seeding until the host starts it again.
 *
 * <p>The service is not exported and is never started automatically.
 */
public final class NodestoneSeedService extends Service {

    /** Optional notification title override (String). */
    public static final String EXTRA_NOTIFICATION_TITLE =
            "io.nodestone.sdk.extra.NOTIFICATION_TITLE";

    /** Optional notification text override (String). */
    public static final String EXTRA_NOTIFICATION_TEXT =
            "io.nodestone.sdk.extra.NOTIFICATION_TEXT";

    /** Optional small-icon resource id override (int). */
    public static final String EXTRA_NOTIFICATION_ICON =
            "io.nodestone.sdk.extra.NOTIFICATION_ICON";

    private static final String CHANNEL_ID = "nodestone_seeding";
    private static final int NOTIFICATION_ID = 0x4e53;
    private static final String WAKE_LOCK_TAG = "nodestone:seeding";
    private static final String DEFAULT_TITLE = "NodeStone";
    private static final String DEFAULT_TEXT = "Sharing files";
    private static final String MULTICAST_LOCK_TAG = "nodestone:lsd";

    private static final AtomicReference<NodestoneSeedService> RUNNING =
            new AtomicReference<>();

    private PowerManager.WakeLock wakeLock;
    private WifiManager.MulticastLock multicastLock;

    /** Whether a foreground seeding service is currently running. */
    public static boolean isRunning() {
        return RUNNING.get() != null;
    }

    /**
     * Starts background seeding with the default notification text.
     *
     * @throws IllegalStateException when the app is not allowed to start a
     *         foreground service from its current state
     */
    public static void start(Context context) {
        start(context, null, null, 0);
    }

    /**
     * Starts background seeding, or updates the notification of a service that
     * is already running.
     *
     * @param context any context; the application context is used
     * @param title notification title; null keeps the default
     * @param text notification text; null keeps the default
     * @param iconResourceId small-icon drawable resource; 0 keeps the default
     */
    public static void start(Context context, String title, String text, int iconResourceId) {
        if (context == null) {
            throw new NullPointerException("context");
        }
        Context appContext = context.getApplicationContext() != null
                ? context.getApplicationContext()
                : context;
        Intent intent = new Intent(appContext, NodestoneSeedService.class);
        if (title != null) {
            intent.putExtra(EXTRA_NOTIFICATION_TITLE, title);
        }
        if (text != null) {
            intent.putExtra(EXTRA_NOTIFICATION_TEXT, text);
        }
        if (iconResourceId != 0) {
            intent.putExtra(EXTRA_NOTIFICATION_ICON, iconResourceId);
        }
        appContext.startForegroundService(intent);
    }

    /** Stops the foreground service and releases its wake/multicast locks. */
    public static void stop(Context context) {
        if (context == null) {
            throw new NullPointerException("context");
        }
        Context appContext = context.getApplicationContext() != null
                ? context.getApplicationContext()
                : context;
        appContext.stopService(new Intent(appContext, NodestoneSeedService.class));
    }

    @Override
    public void onCreate() {
        super.onCreate();
        createNotificationChannel();
        acquireLocks();
        RUNNING.set(this);
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String title = intent != null ? intent.getStringExtra(EXTRA_NOTIFICATION_TITLE) : null;
        String text = intent != null ? intent.getStringExtra(EXTRA_NOTIFICATION_TEXT) : null;
        int icon = intent != null
                ? intent.getIntExtra(EXTRA_NOTIFICATION_ICON, 0)
                : 0;
        if (title == null || title.isEmpty()) {
            title = DEFAULT_TITLE;
        }
        if (text == null || text.isEmpty()) {
            text = DEFAULT_TEXT;
        }
        if (icon == 0) {
            icon = android.R.drawable.stat_sys_download;
        }

        Notification.Builder builder = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                ? new Notification.Builder(this, CHANNEL_ID)
                : new Notification.Builder(this);
        builder.setContentTitle(title)
                .setContentText(text)
                .setSmallIcon(icon)
                .setOngoing(true);
        Intent launch = getPackageManager().getLaunchIntentForPackage(getPackageName());
        if (launch != null) {
            builder.setContentIntent(PendingIntent.getActivity(
                    this,
                    0,
                    launch,
                    PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE));
        }
        Notification notification = builder.build();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                    NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
        } else {
            startForeground(NOTIFICATION_ID, notification);
        }
        return START_NOT_STICKY;
    }

    /**
     * Android 15+ foreground-service timeout for {@code dataSync}. Background
     * seeding ends here; the client itself stays open for when the app is back
     * in the foreground.
     */
    @Override
    public void onTimeout(int startId) {
        stopSelf();
    }

    @Override
    public void onDestroy() {
        RUNNING.compareAndSet(this, null);
        releaseLocks();
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    private void createNotificationChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            return;
        }
        NotificationManager manager = getSystemService(NotificationManager.class);
        if (manager == null || manager.getNotificationChannel(CHANNEL_ID) != null) {
            return;
        }
        NotificationChannel channel = new NotificationChannel(
                CHANNEL_ID,
                "NodeStone seeding",
                NotificationManager.IMPORTANCE_LOW);
        channel.setDescription("Keeps background seeding active");
        manager.createNotificationChannel(channel);
    }

    @SuppressLint("WakelockTimeout")
    private void acquireLocks() {
        try {
            PowerManager power = (PowerManager) getSystemService(POWER_SERVICE);
            if (power != null) {
                PowerManager.WakeLock lock = power.newWakeLock(
                        PowerManager.PARTIAL_WAKE_LOCK,
                        WAKE_LOCK_TAG);
                lock.setReferenceCounted(false);
                lock.acquire();
                wakeLock = lock;
            }
        } catch (RuntimeException missingPermission) {
            wakeLock = null;
        }
        try {
            WifiManager wifi = (WifiManager) getApplicationContext()
                    .getSystemService(Context.WIFI_SERVICE);
            if (wifi != null) {
                WifiManager.MulticastLock lock = wifi.createMulticastLock(MULTICAST_LOCK_TAG);
                lock.setReferenceCounted(false);
                lock.acquire();
                multicastLock = lock;
            }
        } catch (RuntimeException missingPermissionOrWifi) {
            multicastLock = null;
        }
    }

    private void releaseLocks() {
        if (wakeLock != null) {
            if (wakeLock.isHeld()) {
                wakeLock.release();
            }
            wakeLock = null;
        }
        if (multicastLock != null) {
            if (multicastLock.isHeld()) {
                multicastLock.release();
            }
            multicastLock = null;
        }
    }
}
