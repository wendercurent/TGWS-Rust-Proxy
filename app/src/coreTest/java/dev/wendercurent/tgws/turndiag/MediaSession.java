package dev.wendercurent.tgws.turndiag;

import java.io.IOException;
import java.net.*;
import java.util.*;
import java.util.concurrent.*;
import java.util.concurrent.atomic.*;
import java.util.function.BooleanSupplier;
import java.util.function.IntPredicate;
import java.util.function.LongSupplier;

/** The VPN service owns the TUN. This session owns its per-source UDP TURN sockets. */
@androidx.annotation.RequiresApi(26)
final class MediaSession implements AutoCloseable {
    interface DatagramBinder {
        InetAddress[] resolve(String host) throws IOException;
        void bind(DatagramSocket socket) throws IOException;
    }
    interface Sink {
        void frame(byte[] body) throws Exception;
        void failure(String code);
    }
    static final class Limit extends IOException {
        final String code;
        Limit(String code) {
            this.code = code;
        }
    }
    static String code(Exception e) {
        if (e instanceof Limit)
            return ((Limit) e).code;
        if (e instanceof CallTrialProfile.Invalid)
            return ((CallTrialProfile.Invalid) e).code;
        return Stun.failureCode(e);
    }
    private static final int TUN = 0xc0000201, MAX = 3 * 1024 * 1024;
    private static final int[] NETWORK = {0x5b6c3800, 0x5b6c0400, 0x5b6c0800, 0x5b6c1000, 0x5b6c0c00,
        0x959aa000, 0x5b69c000, 0x5b6c1400, 0xb94c9700};
    private static final int[] MASK = {22, 22, 22, 22, 22, 20, 23, 22, 24};
    static boolean telegram(int ip) {
        for (int i = 0; i < NETWORK.length; i++)
            if ((ip & (-1 << (32 - MASK[i]))) == NETWORK[i])
                return true;
        return false;
    }
    private final CallTrialProfile profile;
    final boolean personal;
    private final Timer maintenance = new Timer("turn-maintenance", true);
    private boolean ready;
    private final DatagramBinder binder;
    private final Sink sink;
    private final IntPredicate allow;
    private final BooleanSupplier cancelled;
    private final AtomicBoolean stopping = new AtomicBoolean(), cleaned = new AtomicBoolean();
    private final AtomicLong expiredSourcePackets = new AtomicLong();
    private final AtomicInteger liveAllocations = new AtomicInteger();
    private final AtomicLong total = new AtomicLong(), up = new AtomicLong(), down = new AtomicLong();
    private final AtomicInteger allocations = new AtomicInteger(), permissions = new AtomicInteger(),
                                acks = new AtomicInteger();
    private final List<MediaFlow> all = new CopyOnWriteArrayList<>();
    private final Map<Integer, MediaFlow> owners = new HashMap<>();
    private final LongSupplier clock;
    private final long started;
    private MediaFlow first;
    private final Timer deadline = new Timer("call-trial-expiry", true);
    MediaSession(CallTrialProfile profile, DatagramBinder binder, Sink sink, IntPredicate allow,
        BooleanSupplier cancelled) {
        this(profile,binder,sink,allow,cancelled,false);
    }

    MediaSession(CallTrialProfile profile, DatagramBinder binder, Sink sink, IntPredicate allow,
        BooleanSupplier cancelled, boolean personal) {
        this(profile,binder,sink,allow,cancelled,personal,()->TimeUnit.NANOSECONDS.toMillis(System.nanoTime()));
    }

    MediaSession(CallTrialProfile profile, DatagramBinder binder, Sink sink, IntPredicate allow,
        BooleanSupplier cancelled, boolean personal, LongSupplier clock) {
        this.clock=clock;
        this.started=clock.getAsLong();
        this.personal=personal;
        this.profile = profile;
        this.binder = binder;
        this.sink = sink;
        this.allow = allow;
        this.cancelled = cancelled;
    }
    boolean forwarding() {
        return !stopping.get() && !cancelled.getAsBoolean()
            && (personal || now() - started < TrialLimits.DURATION_MS)
            && (!credentialsExpired() || mayKeepAllocation());
    }
    private boolean credentialsExpired() {
        return profile.expiresAt > 0 && System.currentTimeMillis() / 1000 >= profile.expiresAt;
    }
    private boolean mayKeepAllocation() {
        return personal && profile.supportsExistingAllocationAfterExpiry() && liveAllocations.get() > 0;
    }
    void requireAllocationCredentials() throws Exception {
        profile.requireFresh();
    }
    boolean allowed(int ip) {
        return allow.test(ip);
    }
    void allocationReady() {
        liveAllocations.incrementAndGet();
        allocations.incrementAndGet();
    }
    void permissionReady() {
        permissions.incrementAndGet();
    }
    static String displayReason(Exception e) {
        return code(e);
    }
    private void check() throws Exception {
        if (!mayKeepAllocation()) profile.requireFresh();
        if (!personal && now() - started >= TrialLimits.DURATION_MS) throw new Limit("time");
        if (!forwarding()) throw new Limit("stopped");
    }
    private void claim(int n) throws Limit {
        for (;;) {
            long cur = total.get();
            if (n < 1 || n > 1472 || (!personal && cur + n > MAX) || cur > Long.MAX_VALUE - n)
                throw new Limit("byte_budget");
            if (total.compareAndSet(cur, cur + n))
                return;
        }
    }
    void abort(Exception e) {
        if (stopping.compareAndSet(false, true)) {
            String reason = code(e);
            Thread t = new Thread(() -> sink.failure(reason), "call-trial-failure");
            t.setDaemon(true);
            t.start();
        }
    }
    private MediaFlow newFlow() throws Exception {
        requireAllocationCredentials();
        check();
        if (all.size() >= 8)
            throw new Limit("source_limit");
        MediaFlow flow = new MediaFlow(this, profile.credential(), new MediaUdp(profile.host,profile.udpPort,binder));
        synchronized (all) {
            check();
            all.add(flow);
        }
        flow.open();
        check();
        return flow;
    }
    synchronized void start() throws Exception {
        requireAllocationCredentials();
        check();
        if (ready) throw new Limit("already_started");
        long expiryMillis=profile.expiresAt==0 ? Long.MAX_VALUE :
            Math.max(1,profile.expiresAt*1000-System.currentTimeMillis());
        long millis=personal ? expiryMillis : Math.min(105000,expiryMillis);
        if(millis!=Long.MAX_VALUE) deadline.schedule(new TimerTask() {
            @Override public void run() {
                if (!mayKeepAllocation()) abort(new Limit(credentialsExpired() ? "expired" : "time"));
            }
        },millis);
        first=newFlow();
        ready=true;
        if(personal) maintenance.schedule(new TimerTask() {
            @Override public void run() {
                try { maintain(now()); } catch(Exception failure) { if (!stopping.get()) abort(failure); }
            }
        },500,1000);
    }
    long now() { return clock.getAsLong(); }

    void maintain(long time) throws Exception {
        check();
        for(MediaFlow flow:all) {
            synchronized(this) {
                if (!ready || !all.contains(flow)) continue;
                if (flow.idle(time)) {
                    owners.values().remove(flow);
                    if (first==flow) first=null;
                    // Serialise removal with close() taking its own snapshot.
                    if(flow.release()) acks.incrementAndGet();
                    flow.close();
                    flow.clear();
                    all.remove(flow);
                    liveAllocations.decrementAndGet();
                    check();
                    continue;
                }
            }
            flow.maintain(time);
        }
    }
    synchronized void send(byte[] body) throws Exception {
        check();
        if (!ready || body.length < 13 || body.length > 1484)
            throw new Limit("frame_size");
        int localIp = Stun.integer(body, 0), localPort = Stun.word(body, 4), ip = Stun.integer(body, 6),
            port = Stun.word(body, 10);
        if (localIp != TUN || localPort == 0 || port == 0 || !allowed(ip))
            throw new Limit("scope");
        int length = body.length - 12;
        MediaFlow flow = owners.get(localPort);
        if (flow == null) {
            if (first == null && credentialsExpired() && mayKeepAllocation()) {
                // A new local source needs its own allocation. Preserve already admitted calls.
                expiredSourcePackets.incrementAndGet();
                return;
            }
            flow = first == null ? newFlow() : first;
            first=null;
            flow.assign(localPort);
            owners.put(localPort, flow);
        }
        claim(length);
        flow.send(ip, port, Arrays.copyOfRange(body, 12, body.length));
        up.addAndGet(length);
    }
    void deliver(int remoteIp, int remotePort, int localPort, byte[] payload) throws Exception {
        synchronized (sink) {
            check();
            claim(payload.length);
            byte[] body = new byte[12 + payload.length];
            System.arraycopy(Stun.u32(remoteIp), 0, body, 0, 4);
            Stun.put(body, 4, remotePort);
            System.arraycopy(Stun.u32(TUN), 0, body, 6, 4);
            Stun.put(body, 10, localPort);
            System.arraycopy(payload, 0, body, 12, payload.length);
            sink.frame(body);
            down.addAndGet(payload.length);
        }
    }
    boolean releaseConfirmed() {return allocations.get() > 0 && acks.get() == allocations.get();}
    String summary() {
        return "up=" + up.get() + " down=" + down.get() + " allocations=" + allocations.get()
            + " permissions=" + permissions.get() + " released=" + acks.get()
            + " expired_source_packets=" + expiredSourcePackets.get();
    }
    public void close() {
        stopping.set(true);
        deadline.cancel();
        maintenance.cancel();
        if (!cleaned.compareAndSet(false, true))
            return;
        List<MediaFlow> snapshot;
        synchronized (all) {
            snapshot = new ArrayList<>(all);
        }
        CountDownLatch finished = new CountDownLatch(snapshot.size());
        for (MediaFlow flow : snapshot) {
            Thread t = new Thread(() -> {
                try {
                    if (flow.release())
                        acks.incrementAndGet();
                } finally {
                    flow.close();
                    flow.clear();
                    finished.countDown();
                }
            }, "call-trial-release");
            t.setDaemon(true);
            t.start();
        }
        try {
            finished.await(1450, TimeUnit.MILLISECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        for (MediaFlow flow : snapshot)
            flow.close();
        profile.clear();
    }
}
