package dev.wendercurent.tgws.turndiag;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.VpnService;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.os.SystemClock;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.system.StructPollfd;
import android.util.Log;
import java.io.FileDescriptor;
import java.io.IOException;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.TimeUnit;

/** In-process, user-started, single-session route for one official Telegram installation. */
@androidx.annotation.RequiresApi(26)
public final class CallRouteService extends VpnService {
    public interface Relay {
        void send(byte[] frame) throws Exception;
        void close();
        String summary();
    }
    public interface Receiver {
        void onFrame(byte[] frame) throws Exception;
        void onFailure(String code);
    }

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final CallSessions<Run> GATE = new CallSessions<>();
    private static final String STOP = "dev.wendercurent.tgws.turndiag.STOP";
    private static final int NOTICE = 21444;
    private static String lastStatus = "Маршрут выключен.";
    private static String lastCode = "", lastHost = "", lastMode = "idle";
    private static long lastElapsed, lastTx, lastRx;
    private static CallTrialProfile checkedProfile;
    private volatile Run own;

    /** UI reads ownership, lifecycle and both counters from the same observation. */
    public static final class Snapshot {
        public final String state, mode, profileId, reason;
        public final long sessionId, elapsedSeconds, txBytes, rxBytes;
        public final boolean active, routed;
        private Snapshot(String state, String mode, String profileId, String reason, long sessionId,
                         long elapsed, long tx, long rx, boolean active, boolean routed) {
            this.state=state; this.mode=mode; this.profileId=profileId; this.reason=reason;
            this.sessionId=sessionId; this.elapsedSeconds=elapsed; this.txBytes=tx; this.rxBytes=rx;
            this.active=active; this.routed=routed;
        }
    }
    public static Snapshot snapshot() {
        synchronized (GATE) {
            Run r = GATE.current();
            if (r == null) {
                String state = lastCode.isEmpty() || "user".equals(lastCode) ? "idle" : "error";
                return new Snapshot(state, lastMode, GATE.lastProfileId(), lastCode, GATE.lastId(),
                    lastElapsed, lastTx, lastRx, false, false);
            }
            synchronized (r) {
                synchronized (r.limits) {
                    boolean routed = r.routed && !r.closed;
                    return new Snapshot(r.closed ? "stopping" : routed ? "active" : "connecting",
                        r.personal ? "personal" : "trial", GATE.profileId(),
                        r.endedWith == null ? "" : r.endedWith, r.ticket,
                        (SystemClock.elapsedRealtime()-r.started)/1000, r.limits.tx(), r.limits.rx(), true, routed);
                }
            }
        }
    }


    public static String state() {
        synchronized (GATE) {
            if (GATE.current() == null) return lastCode.isEmpty() || "user".equals(lastCode) ? "idle" : "error";
            if (GATE.current().closed) return "stopping";
            return GATE.current().routed ? "active" : "connecting";
        }
    }
    public static String mode() { synchronized (GATE) { return GATE.current() == null ? lastMode : (GATE.current().personal ? "personal" : "trial"); } }
    public static String providerHost() { synchronized (GATE) { return GATE.current() == null ? lastHost : GATE.current().profile.host; } }
    public static String stopCode() { synchronized (GATE) { return lastCode; } }
    public static long elapsedSeconds() { synchronized (GATE) { return GATE.current() == null ? lastElapsed : (SystemClock.elapsedRealtime()-GATE.current().started)/1000; } }
    public static long txBytes() { synchronized (GATE) { return GATE.current() == null ? lastTx : GATE.current().limits.tx(); } }
    public static long rxBytes() { synchronized (GATE) { return GATE.current() == null ? lastRx : GATE.current().limits.rx(); } }

    public static long sessionId() { synchronized (GATE) { return GATE.id(); } }
    public static String activeProfileId() { synchronized (GATE) { return GATE.profileId(); } }
    public static long lastCompletedSessionId() { synchronized (GATE) { return GATE.lastId(); } }
    public static String lastCompletedProfileId() { synchronized (GATE) { return GATE.lastProfileId(); } }

    public static boolean routed() {
        synchronized (GATE) {
            return GATE.current() != null && GATE.current().routed && !GATE.current().closed;
        }
    }
    public static boolean active() {
        synchronized (GATE) {
            return GATE.current() != null;
        }
    }
    public static String status() {
        synchronized (GATE) {
            if (GATE.current() == null)
                return lastStatus;
            return GATE.current().phase + "\n" + GATE.current().limits.totals(SystemClock.elapsedRealtime());
        }
    }

    static boolean allowedPackage(String name) {
        return "org.telegram.messenger".equals(name) || "org.telegram.messenger.web".equals(name);
    }

    private static boolean physical(NetworkCapabilities caps) {
        return caps != null && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            && !caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
            && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            && (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
                || caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR));
    }

    private static boolean usable(NetworkCapabilities caps) {
        return physical(caps) && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED);
    }

    private static Network physicalNetwork(Context context) throws Datagram.Stop {
        ConnectivityManager cm = context.getSystemService(ConnectivityManager.class);
        if (cm == null)
            throw new Datagram.Stop("network");
        for (Network candidate : cm.getAllNetworks()) {
            NetworkCapabilities caps = cm.getNetworkCapabilities(candidate);
            if (caps != null && caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN))
                throw new Datagram.Stop("other_vpn");
        }
        Network currentNetwork = cm.getActiveNetwork();
        if (currentNetwork == null || !usable(cm.getNetworkCapabilities(currentNetwork)))
            throw new Datagram.Stop("network");
        return currentNetwork;
    }

    public static String checkPersonal(Context context, CallTrialProfile profile) throws Exception {
        if(profile==null) throw new IOException("missing_profile");
        synchronized(GATE) {
            if(GATE.current()!=null || checkedProfile!=null) {
                if(checkedProfile!=profile && (GATE.current()==null || GATE.current().profile!=profile)) profile.clear();
                throw new IOException("busy");
            }
            checkedProfile=profile;
        }
        try {
            MediaTurnRelay.check(profile,physicalNetwork(context));
            return "TURN подтвердил выделение и его освобождение";
        } catch(Exception e) {
            throw new IOException(reason(e,"relay"));
        } finally {
            profile.clear();
            synchronized(GATE) {checkedProfile=null;}
        }
    }

    /** Entry point of the explicit bounded diagnostic activity. */
    public static boolean start(Context context, CallTrialProfile profile, String packageName) {
        return profile != null && startSession(context, profile, packageName, profile.profileId, true) != 0;
    }
    public static boolean startPersonal(Context context, CallTrialProfile profile, String packageName) {
        return profile != null && startSession(context, profile, packageName, profile.profileId, false) != 0;
    }

    public static long startSession(Context context, CallTrialProfile profile, String packageName,
                                    String profileId, boolean trial) {
        if (profile == null) return 0;
        synchronized (GATE) {
            if (checkedProfile != null || GATE.current() != null) {
                if (checkedProfile != profile && (GATE.current() == null || GATE.current().profile != profile)) profile.clear();
                return 0;
            }
            final long ticket = GATE.issue();
            try {
                if (!CallSessions.matchesGrant(profileId, profile.profileId, trial))
                    throw new Datagram.Stop("profile_changed");
                if (Build.VERSION.SDK_INT < 26 || !allowedPackage(packageName))
                    throw new Datagram.Stop("telegram");
                ApplicationInfo app = context.getPackageManager().getApplicationInfo(packageName, 0);
                String[] owners = context.getPackageManager().getPackagesForUid(app.uid);
                if (owners == null || owners.length != 1 || !packageName.equals(owners[0]))
                    throw new Datagram.Stop("telegram");
                if (VpnService.prepare(context) != null)
                    throw new Datagram.Stop("consent");
                Network network = physicalNetwork(context);
                Run r = new Run(ticket, profile, packageName, network, !trial);
                lastCode=""; lastTx=0; lastRx=0; lastElapsed=0;
                lastHost=profile.host; lastMode=trial ? "trial" : "personal";
                GATE.attach(ticket, profileId, r);
                try {
                    context.startForegroundService(
                        new Intent(context, CallRouteService.class).putExtra("ticket", r.ticket));
                    MAIN.postDelayed(r.handoffExpiry, 5000);
                    return ticket;
                } catch (RuntimeException e) {
                    GATE.finish(ticket);
                    throw new Datagram.Stop("start");
                }
            } catch (Exception e) {
                GATE.failedOrFinished(ticket, profileId);
                lastCode = reason(e, "telegram"); lastMode=trial ? "trial" : "personal"; lastHost=""; lastTx=0; lastRx=0; lastElapsed=0;
                lastStatus = "Маршрут выключен · " + description(lastCode);
                profile.clear();
                return 0;
            }
        }
    }

    public static void stop(Context context) {
        stopSession(sessionId());
    }

    public static boolean stopSession(long expectedSessionId) {
        Run r;
        synchronized (GATE) { r = GATE.find(expectedSessionId); }
        if (r == null) return false;
        r.end("user");
        return true;
    }

    private void promote(long ticket, boolean personal) {
        NotificationManager nm = getSystemService(NotificationManager.class);
        String channel = "tgws_core_test_calls";
        nm.createNotificationChannel(
            new NotificationChannel(channel, "Испытание звонков", NotificationManager.IMPORTANCE_LOW));
        Intent stop = new Intent(this, CallRouteService.class).setAction(STOP).putExtra("ticket", ticket);
        PendingIntent action =
            PendingIntent.getService(this, (int) ticket, stop, PendingIntent.FLAG_IMMUTABLE);
        startForeground(NOTICE,
            new Notification.Builder(this, channel)
                .setSmallIcon(android.R.drawable.stat_notify_sync)
                .setContentTitle(personal ? "TGWS · звонки Telegram" : "TGWS · проверка маршрута Telegram")
                .setOngoing(true)
                .addAction(new Notification.Action.Builder(null, "Остановить", action).build())
                .build());
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        long ticket = intent == null ? 0 : intent.getLongExtra("ticket", 0);
        Run r;
        synchronized (GATE) {
            r = GATE.current();
        }
        if (intent != null && STOP.equals(intent.getAction())) {
            if (r != null && r.ticket == ticket)
                r.end("user");
            if (r == null)
                stopSelfResult(startId);
            return START_NOT_STICKY;
        }
        if (r == null || r.ticket != ticket || r.closed) {
            // Cancellation can win before Android delivers startForegroundService.
            // Always discharge that start without attaching a VPN or touching a newer owner.
            if (own == null && intent != null && ticket != 0) {
                try {
                    promote(ticket, false);
                } catch (RuntimeException denied) {
                    Log.w("TGWSCallRoute", "Cancelled start could not enter foreground");
                } finally {
                    stopForeground(STOP_FOREGROUND_REMOVE);
                }
            }
            if (r == null || (r.ticket == ticket && r.closed && own == null))
                stopSelfResult(startId);
            return START_NOT_STICKY;
        }
        if (own == r)
            return START_NOT_STICKY;
        own = r;
        try {
            promote(ticket, r.personal);
            if (!r.attach(this)) {
                own = null;
                stopForeground(STOP_FOREGROUND_REMOVE);
                stopSelfResult(startId);
                return START_NOT_STICKY;
            }
            Thread work = new Thread(r, "telegram-udp-route");
            work.start();
        } catch (RuntimeException e) {
            r.end("start");
            r.finished();
            stopSelfResult(startId);
        }
        return START_NOT_STICKY;
    }

    @Override
    public void onRevoke() {
        Run r = own;
        if (r != null)
            r.end("revoke");
        super.onRevoke();
    }
    @Override
    public void onDestroy() {
        Run r = own;
        if (r != null)
            r.end("service");
        own = null;
        super.onDestroy();
    }

    private static final class Run implements Runnable, Receiver {
        final long ticket;
        final CallTrialProfile profile;
        final String packageName;
        final Network underlay;
        final long started = SystemClock.elapsedRealtime();
        final TrialLimits limits;
        final boolean personal;
        String endedWith;
        final ArrayBlockingQueue<byte[]> outbound = new ArrayBlockingQueue<>(32);
        final ArrayBlockingQueue<byte[]> inbound = new ArrayBlockingQueue<>(32);
        volatile boolean closed, routed;
        volatile String phase = "Настройка TURN…";
        private final Runnable deadline = () -> end("time");
        private CallRouteService owner;
        private Relay relay;
        private boolean disposed;
        private final Runnable handoffExpiry = () -> {
            synchronized (this) {
                if (owner != null)
                    return;
            }
            end("start");
        };
        Run(long ticket, CallTrialProfile profile, String packageName, Network underlay, boolean personal) {
            this.personal=personal;
            this.limits=new TrialLimits(started, personal);
            this.ticket = ticket;
            this.profile = profile;
            this.packageName = packageName;
            this.underlay = underlay;
            this.watch = new UnderlayWatch<>(underlay);
        }
        synchronized boolean attach(CallRouteService service) {
            if (closed)
                return false;
            owner = service;
            MAIN.removeCallbacks(handoffExpiry);
            if (!personal) MAIN.postDelayed(
                deadline, Math.max(1, TrialLimits.DURATION_MS - (SystemClock.elapsedRealtime() - started)));
            return true;
        }

        final UnderlayWatch<Network> watch;
        final Runnable recheckValidation = this::recheckPhysical;

        // Android can move this app's default role to the new VPN. That event says
        // nothing about the lifetime of the physical Network bound to the TURN socket.
        final ConnectivityManager.NetworkCallback defaultChanges = new ConnectivityManager.NetworkCallback() {
            @Override public void onAvailable(Network n) { watch.defaultAvailable(n); }
            @Override public void onLost(Network n) { watch.defaultLost(n); }
            @Override public void onCapabilitiesChanged(Network n, NetworkCapabilities caps) {
                String stop = watch.defaultCapabilities(n, usable(caps));
                if (stop != null) end(stop);
            }
        };

        // This is a passive request without VALIDATED. It continues tracking the
        // selected Network across an Android validation flap or VPN-default change.
        final ConnectivityManager.NetworkCallback physicalChanges = new ConnectivityManager.NetworkCallback() {
            @Override public void onLost(Network n) {
                String stop = watch.physicalLost(n);
                if (stop != null) end(stop);
            }
            @Override public void onCapabilitiesChanged(Network n, NetworkCapabilities caps) {
                if (underlay.equals(n)) observePhysical(caps);
            }
        };

        private void observePhysical(NetworkCapabilities caps) {
            if (closed) return;
            final long now = SystemClock.elapsedRealtime();
            String stop = watch.physicalSample(physical(caps),
                caps != null && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED), now);
            if (stop != null) { end(stop); return; }
            MAIN.removeCallbacks(recheckValidation);
            if (watch.recheckAt() >= 0)
                MAIN.postDelayed(recheckValidation, Math.max(1, watch.recheckAt() - now));
        }

        private void recheckPhysical() {
            if (closed) return;
            ConnectivityManager cm = owner.getSystemService(ConnectivityManager.class);
            observePhysical(cm.getNetworkCapabilities(underlay));
        }

        void end(String why) {
            boolean pending;
            synchronized (this) {
                if (closed)
                    return;
                closed = true;
                endedWith = why;
                routed = false;
                MAIN.removeCallbacks(deadline);
                MAIN.removeCallbacks(recheckValidation);
                outbound.clear();
                inbound.clear();
                phase = "Маршрут выключен · " + description(why);
                Log.i("TGWSCallRoute",
                    "stopped=" + why + " " + limits.aggregate(SystemClock.elapsedRealtime()));
                pending = owner == null;
            }
            if (pending)
                finished();
        }

        void finished() {
            synchronized (this) {
                if (disposed)
                    return;
                disposed = true;
            }
            MAIN.removeCallbacks(handoffExpiry);
            profile.clear();
            synchronized (GATE) {
                if (!GATE.finish(ticket))
                    return;
                lastCode = endedWith == null ? "start" : endedWith;
                lastMode = personal ? "personal" : "trial";
                lastElapsed = (SystemClock.elapsedRealtime()-started)/1000;
                lastTx = limits.tx(); lastRx = limits.rx();
                lastStatus = phase + "\n" + limits.totals(SystemClock.elapsedRealtime());
                if (relay != null) {
                    String totals = relay.summary();
                    if (totals != null
                        && totals.matches("up=[0-9]{1,19} down=[0-9]{1,19} allocations=[0-9]{1,12} "
                            + "permissions=[0-9]{1,12} released=[0-9]{1,12} expired_source_packets=[0-9]{1,19}"))
                        lastStatus += "\nTURN " + totals;
                }
            }
            CallRouteService service = owner;
            if (service != null) {
                MAIN.post(() -> stopOwnerIfCurrent(service));
            }
        }

        private void stopOwnerIfCurrent(CallRouteService service) {
            synchronized (GATE) {
                if (service.own != this || GATE.current() != null)
                    return;
                service.stopForeground(STOP_FOREGROUND_REMOVE);
                service.stopSelf();
            }
        }

        @Override
        public void run() {
            ConnectivityManager cm = owner.getSystemService(ConnectivityManager.class);
            // Only this worker may close the descriptor used by poll/read/write.
            // end() requests cancellation via closed. Poll is bounded to 50 ms.
            ParcelFileDescriptor tun = null;
            boolean physicalRegistered = false, defaultRegistered = false;
            try {
                NetworkRequest request = new NetworkRequest.Builder()
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN).build();
                cm.registerNetworkCallback(request, physicalChanges, MAIN);
                physicalRegistered = true;
                cm.registerDefaultNetworkCallback(defaultChanges, MAIN);
                defaultRegistered = true;
                checkNetwork();
                Relay opened = MediaTurnRelay.open(profile, underlay, owner, this,
                    () -> closed || (!personal && SystemClock.elapsedRealtime() - started >= TrialLimits.DURATION_MS), personal);
                if (opened == null)
                    throw new Datagram.Stop("relay");
                relay = opened;
                checkNetwork();
                synchronized (this) {
                    if (closed)
                        throw new Datagram.Stop("user");
                    Builder b = owner.new Builder()
                                    .setSession("TGWS · UDP Telegram")
                                    .setBlocking(false)
                                    .setUnderlyingNetworks(new Network[] {underlay})
                                    .addAllowedApplication(packageName)
                                    .setMtu(Datagram.MTU)
                                    .addAddress("192.0.2.1", 32)
                                    .allowFamily(OsConstants.AF_INET6);
                    for (String cidr : Datagram.ROUTES) {
                        String[] parts = cidr.split("/");
                        b.addRoute(parts[0], Integer.parseInt(parts[1]));
                    }
                    tun = b.establish();
                    if (tun == null)
                        throw new Datagram.Stop("revoke");
                    routed = true;
                    phase = "Маршрут включён";
                    Log.i("TGWSCallRoute", "route=ready");
                }
                Thread send = new Thread(() -> sendPackets(opened), "telegram-udp-send");
                send.setDaemon(true);
                send.start();
                readTun(tun.getFileDescriptor());
            } catch (Exception e) {
                end(reason(e, "relay"));
            } finally {
                end("closed");
                if (tun != null) {
                    try {
                        tun.close();
                    } catch (IOException ignored) {
                    }
                }
                if (physicalRegistered) unregister(cm, physicalChanges);
                if (defaultRegistered) unregister(cm, defaultChanges);
                if (relay != null)
                    try {
                        relay.close();
                    } catch (RuntimeException ignored) {
                    }
                finished();
            }
        }

        private static void unregister(ConnectivityManager cm, ConnectivityManager.NetworkCallback cb) {
            try { cm.unregisterNetworkCallback(cb); } catch (RuntimeException ignored) { }
        }

        private void checkNetwork() throws Datagram.Stop {
            if (closed)
                throw new Datagram.Stop("user");
            limits.checkTime(SystemClock.elapsedRealtime());
            if (VpnService.prepare(owner) != null)
                throw new Datagram.Stop("revoke");
            if (!underlay.equals(physicalNetwork(owner)))
                throw new Datagram.Stop("network_preflight_change");
        }

        private void sendPackets(Relay target) {
            try {
                while (!closed) {
                    byte[] f = outbound.poll(100, TimeUnit.MILLISECONDS);
                    if (f != null && !closed)
                        target.send(f);
                }
            } catch (Exception e) {
                end(reason(e, "relay"));
            }
        }

        private void readTun(FileDescriptor fd) throws Exception {
            StructPollfd entry = new StructPollfd();
            entry.fd = fd;
            StructPollfd[] fds = {entry};
            byte[] buf = new byte[Datagram.MTU + 1];
            byte[] next = null;
            while (!closed) {
                limits.checkTime(SystemClock.elapsedRealtime());
                if (next == null)
                    next = inbound.poll();
                entry.events = (short) (OsConstants.POLLIN | (next == null ? 0 : OsConstants.POLLOUT));
                try {
                    if (Os.poll(fds, 50) == 0 || closed)
                        continue;
                    if ((entry.revents & (OsConstants.POLLERR | OsConstants.POLLHUP | OsConstants.POLLNVAL))
                        != 0)
                        throw new Datagram.Stop("tun");
                    if ((entry.revents & OsConstants.POLLIN) != 0) {
                        int n = Os.read(fd, buf, 0, buf.length);
                        if (n <= 0)
                            throw new Datagram.Stop("tun");
                        byte[] f = Datagram.fromTun(buf, n, limits);
                        if (f == null)
                            limits.skipControl();
                        else {
                            limits.outbound(f, SystemClock.elapsedRealtime());
                            if (!outbound.offer(f))
                                throw new Datagram.Stop("backpressure");
                        }
                    }
                    if (next != null && (entry.revents & OsConstants.POLLOUT) != 0) {
                        if (Os.write(fd, next, 0, next.length) != next.length)
                            throw new Datagram.Stop("tun");
                        next = null;
                    }
                } catch (ErrnoException e) {
                    if (e.errno != OsConstants.EINTR && e.errno != OsConstants.EAGAIN)
                        throw e;
                }
            }
        }

        @Override
        public void onFrame(byte[] f) throws Exception {
            if (closed)
                return;
            try {
                limits.inbound(f, SystemClock.elapsedRealtime());
                if (!inbound.offer(Datagram.packet(f)))
                    throw new Datagram.Stop("backpressure");
            } catch (Exception e) {
                end(reason(e, "reply"));
                throw e;
            }
        }
        @Override
        public void onFailure(String code) {
            end(reasonCode(code));
        }
    }

    private static String description(String why) {
        switch (why) {
            case "profile_changed":
                return "выбранный профиль изменился";
            case "tcp":
                return "обнаружен TCP Telegram, обычный маршрут восстановлен";
            case "time":
                return "истекли 105 секунд";
            case "no_reply":
                return "нет обратного UDP в течение 20 секунд";
            case "network_pin_lost": return "исходная физическая сеть потеряна";
            case "network_pin_unusable": return "исходная физическая сеть недоступна";
            case "network_pin_unvalidated": return "Android не подтвердил доступ в интернет на исходной сети";
            case "network_default_switched": case "network_preflight_change": return "изменилась основная физическая сеть";
            case "network":
                return "изменилась основная сеть";
            case "signed_turn_486":
                return "TURN подтвердил исчерпание квоты выделений (486)";
            case "unsigned_turn_486":
                return "получен ответ TURN 486 без подтверждённой подписи";
            case "signed_turn_401":
                return "TURN отклонил данные доступа (401)";
            case "unsigned_turn_401":
                return "получен ответ TURN 401 без подтверждённой подписи";
            case "expired":
                return "срок доступа истёк. Включите заново для получения свежего доступа.";
            case "SocketTimeoutException":
            case "timeout_no_frame":
            case "timeout_partial_frame":
                return "ответ TURN не получен вовремя";
            case "user":
                return "по запросу пользователя";
            case "revoke":
                return "Android отозвал VPN";
            case "quota":
            case "backpressure":
            case "flows":
                return "достигнут лимит испытания";
            default:
                return why;
        }
    }

    private static String reason(Exception e, String fallback) {
        if (e instanceof Datagram.Stop)
            return reasonCode(((Datagram.Stop) e).reason);
        if ("relay".equals(fallback))
            return reasonCode(MediaSession.displayReason(e));
        return fallback;
    }
    private static String reasonCode(String code) {
        if (code == null)
            return "relay";
        switch (code) {
            case "profile_changed": case "release_unconfirmed": case "short_allocation": case "source_limit": case "peer_limit": case "byte_budget": case "scope": case "deadline":
            case "relay":
            case "tcp":
            case "time":
            case "no_reply":
            case "consent":
            case "other_vpn":
            case "network_pin_lost": case "network_pin_unusable": case "network_pin_unvalidated":
            case "network_default_switched": case "network_preflight_change":
            case "network":
            case "start":
            case "user":
            case "revoke":
            case "service":
            case "closed":
            case "telegram":
            case "flows":
            case "quota":
            case "backpressure":
            case "reply":
            case "tun":
            case "timeout_no_frame":
            case "timeout_partial_frame":
            case "expired":
            case "cleared":
            case "missing_udp_grant":
            case "permission":
            case "budget":
            case "SocketTimeoutException":
            case "UnknownHostException":
            case "fragment":
            case "protocol":
            case "control_limit":
            case "length":
            case "ip_header":
            case "ip_family":
            case "ip_checksum":
            case "udp_checksum":
            case "local_source":
            case "destination":
            case "udp_port":
                return code;
            default:
                return code.matches("(signed|unsigned)_turn_[3-6][0-9]{2}") ? code : "relay";
        }
    }
}
