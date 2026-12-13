package dev.wendercurent.tgws.turndiag;

import static org.junit.Assert.*;

import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.security.cert.Certificate;
import java.util.concurrent.atomic.AtomicInteger;
import javax.net.ssl.*;
import org.junit.Test;

public class RstreamIssuerTest {
    static class Response extends HttpsURLConnection {
        final int code;
        byte[] body = "{}".getBytes(StandardCharsets.UTF_8);
        final ByteArrayOutputStream request = new ByteArrayOutputStream();
        boolean disconnected;
        Response(URL url, int code) {
            super(url);
            this.code = code;
        }
        public void disconnect() {
            disconnected = true;
        }
        public void connect() {}
        public boolean usingProxy() {
            return false;
        }
        public String getCipherSuite() {
            return "synthetic";
        }
        public Certificate[] getLocalCertificates() {
            return null;
        }
        public Certificate[] getServerCertificates() {
            return null;
        }
        public int getResponseCode() {
            return code;
        }
        public InputStream getInputStream() {
            return new ByteArrayInputStream(body);
        }
        public OutputStream getOutputStream() {
            return request;
        }
        public String getHeaderField(String key) {
            return "Retry-After".equals(key) && code == 429 ? "120" : null;
        }
    }
    @Test
    public void exactHttpsOriginAndBearerPostAndNoRedirect() throws Exception {
        final Response[] seen = new Response[1];
        RstreamIssuer issuer = new RstreamIssuer(url -> seen[0] = new Response(url, 200));
        issuer.fetch("p.region-2", false, "only-for-test");
        Response c = seen[0];
        assertEquals("https://rstream.io/api/projects/tunnels/resolve/p.region-2/turn-server/credentials",
            c.getURL().toString());
        assertEquals("POST", c.getRequestMethod());
        assertEquals("Bearer only-for-test", c.getRequestProperty("Authorization"));
        assertFalse(c.getUseCaches());
        assertFalse(c.getInstanceFollowRedirects());
        assertTrue(c.disconnected);
        assertEquals("{\"ttlSeconds\":3600}", c.request.toString("UTF-8"));
        assertEquals("https://rstream.io/api/projects/tunnels/own-id/turn-server/credentials",
            RstreamIssuer.endpoint("own-id", true).toString());
        for (String bad :
            new String[] {"../other", "a/b", "a%2fb", "https://x.example", "p?q=x", "a\r\nheader"})
            assertThrows(Exception.class, () -> RstreamIssuer.endpoint(bad, false));
    }
    @Test
    public void retriesTransientOnceAndNeverRetriesAuthenticationTlsOrRedirect() throws Exception {
        AtomicInteger n = new AtomicInteger();
        RstreamIssuer transientIssuer =
            new RstreamIssuer(url -> new Response(url, n.incrementAndGet() == 1 ? 503 : 200));
        transientIssuer.fetch("one", false, "test");
        assertEquals(2, n.get());
        for (int code : new int[] {301, 400, 401, 403, 404, 409, 429}) {
            n.set(0);
            RstreamIssuer direct = new RstreamIssuer(url -> {
                n.incrementAndGet();
                return new Response(url, code);
            });
            RstreamIssuer.Failure e =
                assertThrows(RstreamIssuer.Failure.class, () -> direct.fetch("one", false, "test"));
            assertEquals("api_" + code, e.code);
            assertEquals(1, n.get());
            if (code == 429)
                assertEquals(120, e.retryAfter);
        }
        n.set(0);
        RstreamIssuer tls = new RstreamIssuer(url -> {
            n.incrementAndGet();
            throw new SSLHandshakeException("fixture");
        });
        assertEquals(
            "api_tls", assertThrows(RstreamIssuer.Failure.class, () -> tls.fetch("one", false, "test")).code);
        assertEquals(1, n.get());
    }
    @Test
    public void responseSizeBound() throws Exception {
        assertThrows(RstreamIssuer.Failure.class,
            () -> RstreamIssuer.readBounded(new ByteArrayInputStream(new byte[32769]), 32768));
    }
}
