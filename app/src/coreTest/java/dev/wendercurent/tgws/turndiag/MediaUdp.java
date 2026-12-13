package dev.wendercurent.tgws.turndiag;

import java.io.Closeable;
import java.io.IOException;
import java.net.*;
import java.util.Arrays;

@androidx.annotation.RequiresApi(26)
final class MediaUdp implements Closeable {
    private final String host;
    private final int port;
    private final MediaSession.DatagramBinder binder;
    private volatile DatagramSocket socket;
    private boolean closed;
    MediaUdp(String host, int port, MediaSession.DatagramBinder binder) {
        this.port=port;
        this.host = host;
        this.binder = binder;
    }
    void open() throws IOException {
        DatagramSocket created = new DatagramSocket();
        synchronized (this) {
            if (closed) {
                created.close();
                throw new SocketException("closed");
            }
            socket = created;
        }
        try {
            binder.bind(created);
            for (InetAddress addr : binder.resolve(host))
                if (addr instanceof Inet4Address) {
                    created.connect(addr, port);
                    return;
                }
            throw new UnknownHostException();
        } catch (IOException | RuntimeException failure) {
            created.close();
            throw failure;
        }
    }
    void send(byte[] payload) throws Exception {
        byte[] wire = Stun.fingerprint(payload);
        socket.send(new DatagramPacket(wire, wire.length));
    }
    Stun.Frame receive(int timeout) throws Exception {
        DatagramSocket s = socket;
        s.setSoTimeout(timeout);
        byte[] buf = new byte[Stun.MAX + 1];
        DatagramPacket packet = new DatagramPacket(buf, buf.length);
        try {
            s.receive(packet);
        } catch (SocketTimeoutException e) {
            throw new Stun.FrameTimeout(false);
        }
        return new Stun.Frame(Arrays.copyOfRange(buf, 0, packet.getLength()));
    }
    public synchronized void close() {
        closed = true;
        DatagramSocket s = socket;
        if (s != null)
            s.close();
    }
}
