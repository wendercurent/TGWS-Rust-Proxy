package dev.wendercurent.tgws.turndiag;

import java.io.IOException;
import java.util.Arrays;
import java.util.Map;
import java.util.HashMap;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.*;

@androidx.annotation.RequiresApi(26)
final class MediaFlow {
    private final MediaSession app;
    private final Provider profile;
    private final MediaUdp wire;
    private final Map<Long, Long> peers = new ConcurrentHashMap<>();
    private final Map<Integer, Long> permissions = new HashMap<>();
    private final AtomicBoolean releasing = new AtomicBoolean();
    private volatile long lastTraffic;
    private volatile long refreshAt = Long.MAX_VALUE;
    private static final long PERMISSION_RENEW_MS = 240000; // RFC 8656 permission lifetime is 300 s.
    private TurnAuth auth;
    private volatile Ticket pending;
    private volatile boolean closed, allocationAttempted;
    private volatile int source;
    int lifetime;
    String integrity;

    MediaFlow(MediaSession app, Provider profile, MediaUdp wire) {
        this.wire = wire;
        this.app = app;
        this.lastTraffic=app.now();
        this.profile = profile;
    }
    void assign(int port) throws Exception {
        Stun.need(source == 0 && port > 0);
        source = port;
    }

    private static final class Ticket {
        final byte[] id;
        final ArrayBlockingQueue<Stun.Frame> answer = new ArrayBlockingQueue<>(1);
        Ticket(byte[] id) {
            this.id = id;
        }
    }
    private synchronized Stun.Frame request(Stun.Builder request, byte[] payload, boolean release)
        throws Exception {
        Ticket ticket = new Ticket(request.id);
        pending = ticket;
        try {
            for (int i = 0; i < (release ? 1 : 3); i++) {
                if (closed || (!release && !app.forwarding()))
                    throw new IOException("closed");
                if (request.type == 3) app.requireAllocationCredentials();
                wire.send(payload);
                Stun.Frame reply = waitReply(ticket, release ? 1200 : (800 << i), release);
                if (reply == null)
                    continue;
                Stun.need(reply.type == (request.type | 0x100) || reply.type == (request.type | 0x110));
                return reply;
            }
            throw new Stun.FrameTimeout(false);
        } finally {
            pending = null;
        }
    }
    private Stun.Frame waitReply(Ticket ticket, int millis, boolean release) throws Exception {
        long end = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(millis);
        do {
            if (closed || (!release && !app.forwarding()))
                throw new IOException("closed");
            long left = end - System.nanoTime();
            if (left <= 0)
                break;
            Stun.Frame reply = ticket.answer.poll(
                Math.min(TimeUnit.NANOSECONDS.toMillis(left) + 1, 100), TimeUnit.MILLISECONDS);
            if (reply != null)
                return reply;
        } while (true);
        return null;
    }
    private interface Request {
        Stun.Builder create();
    }
    private synchronized Stun.Frame signed(int method, Request create, boolean release) throws Exception {
        for (int attempt = 0; attempt < (release ? 1 : 2); attempt++) {
            Stun.Builder request = create.create();
            Stun.Frame reply = request(request, auth.sign(request), release);
            boolean ok = reply.type == (method | 0x100);
            if (!ok && reply.attr(auth.integrity) == null)
                throw new Stun.ServerError(reply.error(), false);
            reply.verify(auth.key, auth.integrity);
            if (ok)
                return reply;
            int code = reply.error();
            if (code != 438 || attempt != 0 || release)
                throw new Stun.ServerError(code, true);
            TurnAuth next = new TurnAuth(profile, reply);
            Stun.need(next.integrity == auth.integrity);
            auth.clear();
            auth = next;
        }
        throw new IOException("nonce renewal");
    }
    void open() throws Exception {
        wire.open();
        Thread reader = new Thread(this::receive, "turn-media-receive");
        reader.setDaemon(true);
        reader.start();
        Stun.Builder first = allocate();
        Stun.Frame challenge = request(first, first.bytes(), false);
        if (challenge.type == 0x113 && challenge.error() != 401)
            throw new Stun.ServerError(challenge.error(), false);
        Stun.need(challenge.type == 0x113 && challenge.error() == 401);
        auth = new TurnAuth(profile, challenge);
        integrity = auth.integrity == Stun.MI ? "HMAC-SHA1" : "HMAC-SHA256";
        allocationAttempted = true;
        Stun.Frame reply = signed(3, MediaFlow::allocate, false);
        Stun.validateV4Endpoint(reply.required(0x16));
        rememberLifetime(reply,app.now());
        app.requireAllocationCredentials();
        app.allocationReady();
    }
    private static Stun.Builder allocate() {
        return new Stun.Builder(3).add(0x19, new byte[] {17, 0, 0, 0});
    }

    private void rememberLifetime(Stun.Frame reply,long now) throws Exception {
        byte[] life=reply.required(0x000d);
        Stun.need(life.length==4);
        long seconds=Integer.toUnsignedLong(Stun.integer(life,0));
        if(seconds<2) throw new MediaSession.Limit("short_allocation");
        lifetime=(int)Math.min(seconds,Integer.MAX_VALUE);
        refreshAt=now+Math.min(300000L,seconds*500L);
    }

    boolean idle(long now) {return now-lastTraffic>=TrialLimits.FLOW_IDLE_MS;}

    synchronized void maintain(long now) throws Exception {
        if(closed || releasing.get() || !app.forwarding()) return;
        if(now>=refreshAt) {
            // With no LIFETIME in a refresh request, the server grants its default.
            rememberLifetime(signed(4,()->new Stun.Builder(4),false),app.now());
        }
        peers.entrySet().removeIf(entry -> now-entry.getValue()>=TrialLimits.FLOW_IDLE_MS);
        Map<Integer,Integer> live=new HashMap<>();
        for(long peer:peers.keySet()) live.put((int)(peer>>>16),(int)peer & 65535);
        permissions.keySet().retainAll(live.keySet());
        for(Map.Entry<Integer,Long> lease:permissions.entrySet()) {
            if (now>=lease.getValue()) {
                // A TURN permission covers the IP; the separate local tuple filter also checks port.
                createPermission(lease.getKey(),live.get(lease.getKey()));
            }
        }
    }

    private void createPermission(int ip,int port) throws Exception {
        byte[] address=Stun.xorAddress(Stun.u32(ip),port);
        signed(8,()->new Stun.Builder(8).add(0x12,address),false);
        permissions.put(ip,app.now()+PERMISSION_RENEW_MS);
        app.permissionReady();
    }

    synchronized void send(int ip, int port, byte[] data) throws Exception {
        long tuple = tuple(ip, port);
        byte[] address = Stun.xorAddress(Stun.u32(ip), port);
        long now=app.now();
        if (!peers.containsKey(tuple) && peers.size()>=16) throw new MediaSession.Limit("peer_limit");
        Long due=permissions.get(ip);
        if (due==null || now>=due) createPermission(ip,port);
        peers.put(tuple,now);
        lastTraffic=now;
        if (!app.forwarding())
            throw new IOException("trial ended");
        wire.send(new Stun.Builder(0x16).add(0x12, address).add(0x13, data).bytes());
    }
    private static long tuple(int ip, int port) {
        return (Integer.toUnsignedLong(ip) << 16) | port;
    }
    private void receive() {
        try {
            while (!closed) {
                Stun.Frame frame;
                try {
                    frame = wire.receive(500);
                } catch (Stun.FrameTimeout wait) {
                    continue;
                }
                Ticket ticket = pending;
                if (ticket != null && frame.matches(ticket.id)) {
                    ticket.answer.offer(frame);
                    continue;
                }
                // Only exact tuples previously approved on this allocation can enter the APK.
                if (!app.forwarding() || frame.type != 0x17 || source == 0)
                    continue;
                byte[] addr = frame.required(0x12);
                Stun.validateV4Endpoint(addr);
                int ip = Stun.integer(addr, 4) ^ Stun.COOKIE,
                    port = Stun.word(addr, 2) ^ (Stun.COOKIE >>> 16);
                if (!app.allowed(ip) || !peers.containsKey(tuple(ip, port)))
                    continue;
                byte[] data = frame.attr(0x13);
                if (data == null || data.length < 1 || data.length > 1472)
                    continue;
                long now=app.now();
                if (peers.replace(tuple(ip,port),now)==null) continue;
                lastTraffic=now;
                app.deliver(ip, port, source, data);
            }
        } catch (Exception failure) {
            if (!closed && app.forwarding())
                app.abort(failure);
        }
    }
    boolean release() {
        if (!allocationAttempted || closed || !releasing.compareAndSet(false,true))
            return false;
        try {
            Stun.Frame ack = signed(4, () -> new Stun.Builder(4).add(0x0d, Stun.u32(0)), true);
            byte[] zero = ack.required(0x0d);
            Stun.need(zero.length == 4 && Stun.integer(zero, 0) == 0);
            return true;
        } catch (Exception ignored) {
            return false;
        }
    }
    void close() {
        closed = true;
        wire.close();
    }
    void clear() {
        if (auth != null)
            auth.clear();
    }
}
