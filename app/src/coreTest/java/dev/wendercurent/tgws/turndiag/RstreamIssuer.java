package dev.wendercurent.tgws.turndiag;

import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import javax.net.ssl.HttpsURLConnection;
import javax.net.ssl.SSLException;

/** Managed issuance only. The bearer is sent to one origin and never in a URL. */
@androidx.annotation.RequiresApi(26)
final class RstreamIssuer implements PersonalProfiles.Issuer {
    interface Connections {
        HttpsURLConnection open(URL url) throws IOException;
    }
    private final Connections connections;
    RstreamIssuer() {
        this(url -> (HttpsURLConnection) url.openConnection());
    }
    RstreamIssuer(Connections connections) {
        this.connections = connections;
    }
    static final class Failure extends IOException {
        final String code;
        final long retryAfter;
        Failure(String code, long retryAfter) {
            super(code);
            this.code = code;
            this.retryAfter = retryAfter;
        }
    }
    static URI endpoint(String project, boolean byId) throws Exception {
        if (project == null || !project.matches("[A-Za-z0-9][A-Za-z0-9._-]{0,252}"))
            throw new Failure("invalid_project", 0);
        return new URI("https", "rstream.io",
            "/api/projects/tunnels/" + (byId ? "" : "resolve/") + project + "/turn-server/credentials", null);
    }
    private static long retryAfter(HttpsURLConnection c) {
        String header = c.getHeaderField("Retry-After");
        if (header != null && header.matches("[0-9]{1,9}"))
            return Math.max(1, Long.parseLong(header));
        long date = c.getHeaderFieldDate("Retry-After", -1);
        return date > 0 ? Math.max(1, (date - System.currentTimeMillis() + 999) / 1000) : 30;
    }
    public byte[] fetch(String project, boolean byId, String token) throws Exception {
        URL url = endpoint(project, byId).toURL();
        for (int i = 0;; i++) {
            try {
                return once(url, token);
            } catch (Failure error) {
                if (i != 0 || !(error.code.equals("api_network") || error.code.equals("api_transient"))
                    || error.retryAfter > 0)
                    throw error;
            }
            Thread.sleep(250);
        }
    }
    private byte[] once(URL url, String token) throws Exception {
        HttpsURLConnection c;
        try {
            c = connections.open(url);
        } catch (SSLException tls) {
            throw new Failure("api_tls", 0);
        } catch (IOException io) {
            throw new Failure("api_network", 0);
        }
        try {
            c.setInstanceFollowRedirects(false);
            c.setUseCaches(false);
            c.setConnectTimeout(4000);
            c.setReadTimeout(5000);
            c.setRequestMethod("POST");
            c.setDoOutput(true);
            c.setRequestProperty("Authorization", "Bearer " + token);
            c.setRequestProperty("Content-Type", "application/json");
            c.setRequestProperty("Accept", "application/json");
            byte[] body = "{\"ttlSeconds\":3600}".getBytes(StandardCharsets.US_ASCII);
            c.setFixedLengthStreamingMode(body.length);
            try (OutputStream out = c.getOutputStream()) {
                out.write(body);
            }
            int s = c.getResponseCode();
            if (s == 429)
                throw new Failure("api_429", retryAfter(c));
            if (s == 502 || s == 503 || s == 504)
                throw new Failure(
                    "api_transient", c.getHeaderField("Retry-After") == null ? 0 : retryAfter(c));
            if (s < 200 || s >= 300)
                throw new Failure(s >= 500 ? "api_5xx" : "api_" + s, 0);
            try (InputStream in = c.getInputStream()) {
                return readBounded(in, 32768);
            }
        } catch (Failure known) {
            throw known;
        } catch (SSLException tls) {
            throw new Failure("api_tls", 0);
        } catch (IOException io) {
            throw new Failure("api_network", 0);
        } finally {
            c.disconnect();
        }
    }
    static byte[] readBounded(InputStream in, int max) throws IOException {
        ByteArrayOutputStream data = new ByteArrayOutputStream();
        byte[] buf = new byte[4096];
        int n;
        while ((n = in.read(buf)) != -1) {
            if (data.size() + n > max)
                throw new Failure("invalid_api_response", 0);
            data.write(buf, 0, n);
        }
        return data.toByteArray();
    }
}
