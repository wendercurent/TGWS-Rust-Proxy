package dev.wendercurent.tgws.turndiag;

import java.io.IOException;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.time.Instant;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import org.json.JSONArray;
import org.json.JSONObject;

/** One transient grant imported through SAF. The selected issuer must publish the UDP URL explicitly. */
@androidx.annotation.RequiresApi(26)
public final class CallTrialProfile {
    static final String RSTREAM = "aws-global-1.c.rstream.io", CLOUDFLARE = "turn.cloudflare.com";
    public final String host;
    public final int udpPort;
    public final long expiresAt;
    public final String profileId, profileName, provider, expirySource;
    public final boolean hasUdp, hasTcp, hasTls;
    private final boolean managedProjectGrant;
    private Provider credential;
    static final class Invalid extends IOException {
        final String code;
        Invalid(String code) {
            this.code = code;
        }
    }
    private CallTrialProfile(String host, int udpPort, long expiry, Provider credential,
        boolean managedProjectGrant, String id, String name, String provider, String expirySource,
        boolean hasTcp, boolean hasTls) {
        this.host = host;
        this.udpPort = udpPort;
        this.expiresAt = expiry;
        this.managedProjectGrant = managedProjectGrant;
        this.credential = credential;
        this.profileId = id;
        this.profileName = name;
        this.provider = provider;
        this.expirySource = expirySource;
        this.hasUdp = udpPort > 0;
        this.hasTcp = hasTcp;
        this.hasTls = hasTls;
    }
    public boolean isManagedProjectGrant() {
        return managedProjectGrant;
    }
    public boolean supportsExistingAllocationAfterExpiry() {
        return "xirsys".equals(provider) && host.endsWith(".xirsys.com") && !profileId.isEmpty();
    }
    CallTrialProfile identified(
        String id, String name, String provider, long knownExpiry, String knownSource) {
        boolean useStored = knownExpiry > 0 && (expiresAt == 0 || knownExpiry < expiresAt);
        return new CallTrialProfile(host, udpPort, useStored ? knownExpiry : expiresAt, credential,
            managedProjectGrant, id, name, provider, useStored ? knownSource : expirySource, hasTcp, hasTls);
    }
    boolean sameCredential(CallTrialProfile other) {
        return host.equals(other.host) && udpPort == other.udpPort
            && credential.user.equals(other.credential.user)
            && credential.password.equals(other.credential.password);
    }
    public static CallTrialProfile parse(byte[] raw) throws Exception {
        return parse(raw, 0, System.currentTimeMillis() / 1000);
    }
    static CallTrialProfile parse(byte[] raw, long issuedAt, long now) throws Exception {
        return parse(raw, issuedAt, now, false);
    }
    static CallTrialProfile parse(byte[] raw, long issuedAt, long now, boolean inspect) throws Exception {
        if (raw.length == 0 || raw.length > 32768)
            throw new Invalid("invalid_profile");
        JSONObject doc = new JSONObject(new String(raw, StandardCharsets.UTF_8));
        if (doc.has("tgwsLab"))
            throw new Invalid("unsupported_provider");
        JSONObject envelope = doc;
        if (!doc.has("iceServers") && doc.has("v") && (doc.has("s") || !doc.has("urls"))) {
            if (doc.has("s") && !"ok".equals(doc.opt("s")))
                throw new Invalid("invalid_profile");
            envelope = doc.optJSONObject("v");
            if (envelope == null || !envelope.has("iceServers") || envelope.has("tgwsLab"))
                throw new Invalid("invalid_profile");
        }
        JSONArray servers = entries(envelope);
        List<Endpoint> udp = new ArrayList<>(), tls = new ArrayList<>(), tcp = new ArrayList<>();
        for (int i = 0; i < servers.length(); i++) {
            JSONObject row = servers.getJSONObject(i);
            if (!(row.opt("username") instanceof String) || !(row.opt("credential") instanceof String))
                continue;
            JSONArray urls = list(row.get("urls"));
            for (int j = 0; j < urls.length(); j++) {
                Endpoint e = Endpoint.read(urls.getString(j), row);
                if (e != null)
                    (e.secure ? tls : e.tcp ? tcp : udp).add(e);
            }
        }
        if (!inspect && udp.isEmpty() && (!tls.isEmpty() || !tcp.isEmpty()))
            throw new Invalid(tls.isEmpty() ? "tcp_only" : "tls_only");
        List<Endpoint> choices = udp.isEmpty() && inspect ? (tls.isEmpty() ? tcp : tls) : udp;
        for (Endpoint candidate : choices) {
            long expires =
                earlier(earlier(expiry(doc, false), expiry(envelope, false)), expiry(candidate.row, false));
            long absolute =
                earlier(earlier(expiry(doc, true), expiry(envelope, true)), expiry(candidate.row, true));
            if (!udp.isEmpty() && !tls.isEmpty()) {
                Endpoint pair = null;
                for (Endpoint e : tls)
                    if (candidate.matches(e)) {
                        pair = e;
                        break;
                    }
                if (pair == null)
                    continue;
                expires = earlier(expires, expiry(pair.row, false));
                absolute = earlier(absolute, expiry(pair.row, true));
            }
            String source = expires == 0 ? "unknown" : expires == absolute ? "absolute" : "issued_ttl";
            if (issuedAt > 0) {
                Object ttl = doc.opt("ttl");
                if (!(ttl instanceof Integer || ttl instanceof Long) || ((Number) ttl).longValue() < 1
                    || ((Number) ttl).longValue() > 3600)
                    throw new Invalid("invalid_api_response");
                long apiEnd = issuedAt + ((Number) ttl).longValue();
                if (expires == 0 || apiEnd <= expires) {
                    expires = apiEnd;
                    source = "api_ttl";
                }
            }
            if (expires > 0 && expires <= now)
                throw new Invalid("expired");
            Provider auth = Provider.forCall(candidate.host, candidate.port,
                candidate.row.getString("username"), candidate.row.getString("credential"));
            return new CallTrialProfile(candidate.host, udp.isEmpty() ? 0 : candidate.port, expires, auth,
                issuedAt > 0, "", "", "generic", source, !tcp.isEmpty(), !tls.isEmpty());
        }
        throw new Invalid("missing_udp_grant");
    }

    private static final class Endpoint {
        final URI uri;
        final JSONObject row;
        final String host;
        final int port;
        final boolean secure, tcp;
        Endpoint(URI uri, JSONObject row, boolean secure, boolean tcp) {
            this.uri = uri;
            this.row = row;
            this.secure = secure;
            this.tcp = tcp;
            host = uri.getHost().toLowerCase(Locale.ROOT);
            port = uri.getPort() < 0 ? (secure ? 5349 : 3478) : uri.getPort();
        }
        boolean matches(Endpoint e) {
            return host.equals(e.host) && row.opt("username").equals(e.row.opt("username"))
                && row.opt("credential").equals(e.row.opt("credential"));
        }
        static Endpoint read(String value, JSONObject row) throws Exception {
            boolean tls = value.regionMatches(true, 0, "turns:", 0, 6);
            if (!tls && !value.regionMatches(true, 0, "turn:", 0, 5))
                return null;
            URI u;
            try {
                u = new URI("https://" + value.substring(tls ? 6 : 5));
            } catch (java.net.URISyntaxException bad) {
                throw new Invalid("invalid_profile");
            }
            if (u.getHost() == null || u.getRawUserInfo() != null || !u.getRawPath().isEmpty()
                || u.getRawFragment() != null || u.getRawAuthority().endsWith(":") || u.getPort() == 0
                || u.getPort() > 65535)
                throw new Invalid("invalid_profile");
            String q = u.getRawQuery();
            boolean tcp = "transport=tcp".equalsIgnoreCase(q);
            if (q != null && !tcp && (tls || !"transport=udp".equalsIgnoreCase(q)))
                return null;
            Endpoint endpoint = new Endpoint(u, row, tls, tcp);
            if (!safeHost(endpoint.host))
                throw new Invalid("unsafe_host");
            return endpoint;
        }
    }
    private static boolean safeHost(String host) {
        if (host.length() > 253 || host.indexOf('.') < 1 || host.endsWith(".") || host.endsWith(".localhost")
            || host.endsWith(".local") || host.endsWith(".internal") || host.endsWith(".lan"))
            return false;
        if (host.matches("[0-9.]+")) {
            String[] octets = host.split("\\.", -1);
            byte[] addr = new byte[4];
            if (octets.length != 4)
                return false;
            for (int i = 0; i < 4; i++) {
                if (!octets[i].matches("0|[1-9][0-9]{0,2}"))
                    return false;
                int n = Integer.parseInt(octets[i]);
                if (n > 255)
                    return false;
                addr[i] = (byte) n;
            }
            try {
                return publicRelayAddress(InetAddress.getByAddress(addr));
            } catch (java.net.UnknownHostException impossible) {
                return false;
            }
        }
        for (String label : host.split("\\.", -1))
            if (!label.matches("[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?"))
                return false;
        return true;
    }
    public static boolean publicRelayAddress(InetAddress address) {
        if (!(address instanceof Inet4Address))
            return false;
        byte[] ip = address.getAddress();
        int a = ip[0] & 255, b = ip[1] & 255, c = ip[2] & 255;
        return !(a == 0 || a == 10 || a == 127 || a >= 224 || (a == 100 && b >= 64 && b <= 127)
            || (a == 169 && b == 254) || (a == 172 && b >= 16 && b <= 31)
            || (a == 192 && (b == 168 || (b == 0 && (c == 0 || c == 2)) || (b == 88 && c == 99)))
            || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
            || (a == 203 && b == 0 && c == 113));
    }
    private static JSONArray entries(JSONObject doc) throws Exception {
        boolean wrapped = doc.has("iceServers");
        // When an ICE envelope is present it is authoritative, even if malformed.
        Object value = wrapped ? doc.get("iceServers") : doc;
        if (!(value instanceof JSONObject) && !(value instanceof JSONArray))
            throw new Invalid("invalid_profile");
        JSONArray servers = list(value);
        if (servers.length() == 0)
            throw new Invalid("invalid_profile");
        for (int i = 0; i < servers.length(); i++) {
            if (!(servers.get(i) instanceof JSONObject))
                throw new Invalid("invalid_profile");
            JSONObject entry = servers.getJSONObject(i);
            Object urls = entry.opt("urls");
            if (!(urls instanceof String) && !(urls instanceof JSONArray))
                throw new Invalid("invalid_profile");
            JSONArray addresses = list(urls);
            if (addresses.length() == 0)
                throw new Invalid("invalid_profile");
            for (int j = 0; j < addresses.length(); j++) {
                Object address = addresses.get(j);
                if (!(address instanceof String) || ((String) address).isEmpty())
                    throw new Invalid("invalid_profile");
            }
            if (!wrapped || entry.has("username") || entry.has("credential")) {
                if (!(entry.opt("username") instanceof String) || !(entry.opt("credential") instanceof String)
                    || entry.getString("username").isEmpty() || entry.getString("credential").isEmpty())
                    throw new Invalid("invalid_profile");
            }
        }
        // A TTL is relative to issue time. With no issue or expiry timestamp the server decides
        // validity.
        return servers;
    }

    private static JSONArray list(Object value) {
        return value instanceof JSONArray ? (JSONArray) value : new JSONArray().put(value);
    }
    private static long earlier(long a, long b) {
        return a == 0 ? b : b == 0 ? a : Math.min(a, b);
    }
    private static long expiry(JSONObject object, boolean absoluteOnly) throws Exception {
        long result = 0;
        for (String key : new String[] {"expiresAt", "expires_at", "expiry", "issuedAt", "issued_at"}) {
            if (!object.has(key) || (absoluteOnly && (key.equals("issuedAt") || key.equals("issued_at"))))
                continue;
            String value = object.get(key).toString();
            try {
                long seconds;
                if (value.matches("[0-9]{1,13}")) {
                    long number = Long.parseLong(value);
                    seconds = value.length() > 10 ? number / 1000 : number;
                } else
                    seconds = Instant.parse(value).getEpochSecond();
                if (seconds <= 0)
                    throw new Invalid("expired");
                if (key.equals("issuedAt") || key.equals("issued_at")) {
                    if (!object.has("ttl"))
                        continue;
                    Object ttl = object.get("ttl");
                    if (!(ttl instanceof Integer || ttl instanceof Long) || ((Number) ttl).longValue() < 1)
                        throw new Invalid("invalid_expiry");
                    try {
                        seconds = Math.addExact(seconds, ((Number) ttl).longValue());
                    } catch (ArithmeticException overflow) {
                        throw new Invalid("invalid_expiry");
                    }
                }
                result = earlier(result, seconds);
            } catch (java.time.format.DateTimeParseException invalid) {
                throw new Invalid("invalid_expiry");
            }
        }
        return result;
    }
    void requireFresh() throws Invalid {
        if (expiresAt != 0 && System.currentTimeMillis() / 1000 >= expiresAt)
            throw new Invalid("expired");
    }
    synchronized Provider credential() throws Invalid {
        requireFresh();
        if (credential == null)
            throw new Invalid("cleared");
        return credential;
    }
    public synchronized void clear() {
        credential = null;
    }
}
