package dev.wendercurent.tgws.turndiag;

import java.io.ByteArrayInputStream;
import java.io.Closeable;
import java.io.DataInputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.security.KeyStore;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.TimeUnit;
import javax.net.ssl.SNIHostName;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLParameters;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.SSLSocketFactory;
import javax.net.ssl.TrustManagerFactory;

/** One IPv4 STUN transaction over an authenticated UDP allocation on a TLS stream. */
@androidx.annotation.RequiresApi(26)
final class TurnClient implements Closeable {
    interface Progress {
        void stage(String label);
    }
    private static final String PEER = "stun.cloudflare.com";
    private static final int PEER_PORT = 3478;
    private static final int TIMEOUT_MS = 6000;
    private final Progress progress;
    private final Socket plain = new Socket();
    private SSLSocket tls;
    private DataInputStream in;
    private OutputStream out;
    private TurnAuth auth;
    private Provider provider;
    private volatile boolean expired;
    private String current;

    private void mark(String label) {
        current = label;
        progress.stage(label);
    }

    TurnClient(Progress progress) {
        this.progress = progress;
    }
    @Override
    public void close() {
        try {
            plain.close();
        } catch (IOException ignored) {
        }
    }

    void probe(Provider profile) throws Exception {
        provider = profile;
        ScheduledExecutorService timer = Executors.newSingleThreadScheduledExecutor(r -> {
            Thread t = new Thread(r, "turn-deadline");
            t.setDaemon(true);
            return t;
        });
        timer.schedule(() -> {
            expired = true;
            close();
        }, 18, TimeUnit.SECONDS);
        try {
            mark("peer_dns");
            byte[] peer = null;
            for (InetAddress addr : InetAddress.getAllByName(PEER)) {
                if (addr instanceof Inet4Address) {
                    peer = addr.getAddress();
                    break;
                }
            }
            Stun.need(peer != null && !expired);
            mark("turn_tls");
            connect(profile);
            mark("allocate_challenge");
            Stun.Builder first = allocate();
            Stun.Frame initial = request(first, first.bytes());
            Stun.need(initial.type == 0x0113 && initial.error() == 401);
            auth = new TurnAuth(profile, initial);
            mark("allocate_authenticated");
            Stun.Frame allocated = authenticated(3, TurnClient::allocate);
            String failedStage = null;
            try {
                Stun.validateV4Endpoint(allocated.required(0x0016));
                byte[] lifetime = allocated.required(0x000d);
                Stun.need(lifetime.length == 4 && Stun.integer(lifetime, 0) > 0);
                exchange(peer);
            } catch (Exception ex) {
                failedStage = current;
                throw ex;
            } finally {
                // Signal success only after the authenticated zero-lifetime refresh is acknowledged.
                if (!plain.isClosed()) {
                    if (failedStage == null)
                        mark("release");
                    try {
                        Stun.Frame deleted =
                            authenticated(4, () -> new Stun.Builder(4).add(0x000d, Stun.u32(0)));
                        byte[] remaining = deleted.required(0x000d);
                        Stun.need(remaining.length == 4 && Stun.integer(remaining, 0) == 0);
                    } catch (Exception releaseError) {
                        if (failedStage == null)
                            throw releaseError;
                    }
                }
            }
            Stun.need(!expired && !plain.isClosed());
        } finally {
            if (auth != null)
                auth.clear();
            provider = null;
            close();
            timer.shutdownNow();
        }
    }

    private static Stun.Builder allocate() {
        return new Stun.Builder(3).add(0x0019, new byte[] {17, 0, 0, 0});
    }
    private void connect(Provider p) throws Exception {
        SSLSocketFactory factory = (SSLSocketFactory) SSLSocketFactory.getDefault();
        if (p.ca != null) {
            X509Certificate cert =
                (X509Certificate) CertificateFactory.getInstance("X.509").generateCertificate(
                    new ByteArrayInputStream(p.ca));
            cert.checkValidity();
            KeyStore store = KeyStore.getInstance(KeyStore.getDefaultType());
            store.load(null, null);
            store.setCertificateEntry("lab", cert);
            TrustManagerFactory trust =
                TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
            trust.init(store);
            SSLContext context = SSLContext.getInstance("TLS");
            context.init(null, trust.getTrustManagers(), null);
            factory = context.getSocketFactory();
        }
        plain.connect(new InetSocketAddress(p.dial, p.port), TIMEOUT_MS);
        plain.setSoTimeout(TIMEOUT_MS);
        tls = (SSLSocket) factory.createSocket(plain, p.name, p.port, true);
        SSLParameters params = tls.getSSLParameters();
        params.setEndpointIdentificationAlgorithm("HTTPS");
        if (!p.name.matches("[0-9.]+"))
            params.setServerNames(Collections.singletonList(new SNIHostName(p.name)));
        ArrayList<String> protocols = new ArrayList<>();
        for (String v : tls.getEnabledProtocols())
            if (v.equals("TLSv1.2") || v.equals("TLSv1.3"))
                protocols.add(v);
        Stun.need(!protocols.isEmpty());
        params.setProtocols(protocols.toArray(new String[0]));
        tls.setSSLParameters(params);
        tls.setSoTimeout(TIMEOUT_MS);
        tls.startHandshake();
        ((X509Certificate) tls.getSession().getPeerCertificates()[0]).checkValidity();
        in = new DataInputStream(tls.getInputStream());
        out = tls.getOutputStream();
    }
    private Stun.Frame request(Stun.Builder request, byte[] wire) throws Exception {
        out.write(Stun.fingerprint(wire));
        out.flush();
        Stun.Frame reply = Stun.read(in);
        Stun.need(reply.matches(request.id)
            && (reply.type == (request.type | 0x100) || reply.type == (request.type | 0x110)));
        return reply;
    }
    private interface Request {
        Stun.Builder build();
    }
    private Stun.Frame authenticated(int method, Request build) throws Exception {
        for (int attempt = 0; attempt < 2; attempt++) {
            Stun.Builder b = build.build();
            Stun.Frame reply = request(b, auth.sign(b));
            boolean success = reply.type == (method | 0x100);
            if (!success && reply.attr(auth.integrity) == null)
                throw new Stun.ServerError(reply.error(), false);
            reply.verify(auth.key, auth.integrity);
            if (reply.type == (method | 0x100))
                return reply;
            if (attempt == 0 && reply.error() == 438) {
                TurnAuth next = new TurnAuth(provider, reply);
                Stun.need(next.integrity == auth.integrity);
                auth.clear();
                auth = next;
            } else
                throw new Stun.ServerError(reply.error(), true);
        }
        throw new IOException("nonce renewal failed");
    }
    private void exchange(byte[] ip) throws Exception {
        byte[] destination = Stun.xorAddress(ip, PEER_PORT);
        mark("permission");
        authenticated(8, () -> new Stun.Builder(8).add(0x12, destination));
        mark("send_binding");
        Stun.Builder binding = new Stun.Builder(1);
        out.write(Stun.fingerprint(
            new Stun.Builder(0x0016).add(0x12, destination).add(0x13, binding.bytes()).bytes()));
        out.flush();
        mark("data_binding");
        Stun.Frame indication = Stun.read(in);
        Stun.need(indication.type == 0x0017 && Arrays.equals(destination, indication.required(0x12)));
        byte[] data = indication.required(0x13);
        Stun.need(data.length <= 2048);
        Stun.Frame response = new Stun.Frame(data);
        Stun.need(response.type == 0x0101 && response.matches(binding.id));
        Stun.validateV4Endpoint(response.required(0x0020));
    }
}
