package dev.wendercurent.tgws.turndiag;

import android.content.Context;
import android.os.SystemClock;
import java.nio.charset.StandardCharsets;
import java.util.*;
import org.json.JSONObject;

/** Workers own blocking operations. Stored selection identifies the next launch, not a running VPN. */
@androidx.annotation.RequiresApi(26)
public final class PersonalProfiles {
    interface Storage {
        byte[] read() throws Exception;
        void write(byte[] raw) throws Exception;
        void delete() throws Exception;
    }
    interface Issuer {
        byte[] fetch(String project, boolean byId, String token) throws Exception;
    }
    interface Clock {
        long wall();
        long elapsed();
    }
    public static final class Info {
        public final String id, name, provider, kind, project, host, origin, expirySource;
        public final long expiresAt;
        public final boolean selected, hasUdp, hasTcp, hasTls, byId;
        public final int udpPort;
        private Info(JSONObject row, String selectedId) {
            id = row.optString("id", "");
            name = row.optString("name", "");
            provider = row.optString("provider", "");
            kind = row.optString("kind", "none");
            project = row.optString("project", "");
            host = row.optString("host", "");
            origin = kind.equals("rstream") ? "personal" : "unknown";
            expirySource = row.optString("expirySource", "unknown");
            expiresAt = row.optLong("expiresAt", 0);
            selected = !id.isEmpty() && id.equals(selectedId);
            byId = row.optBoolean("byId", false);
            udpPort = row.optInt("udpPort", 0);
            hasUdp = row.optBoolean("hasUdp", false);
            hasTcp = row.optBoolean("hasTcp", false);
            hasTls = row.optBoolean("hasTls", false);
        }
    }
    private static final class Lease {
        final byte[] bytes;
        final long issued, start, expires;
        Lease(byte[] raw, long issued, long start, long expires) {
            bytes = raw.clone();
            this.issued = issued;
            this.start = start;
            this.expires = expires;
        }
        boolean valid(Clock clock, long margin) {
            long age = clock.elapsed() - start;
            return age >= 0 && expires - issued - age > margin && expires - clock.wall() > margin;
        }
    }
    static final class State {
        private final Object[] networkLocks = new Object[16];
        long selectionRevision;
        State() {
            for (int i = 0; i < networkLocks.length; i++) networkLocks[i] = new Object();
        }
        Object network(String id) {
            return networkLocks[id.hashCode() & (networkLocks.length - 1)];
        }
        final Map<String, Lease> leases = new HashMap<>();
        final Map<String, RstreamIssuer.Failure> backoff = new HashMap<>();
        void forget(String id) {
            Lease lease = leases.remove(id);
            if (lease != null)
                Arrays.fill(lease.bytes, (byte) 0);
        }
        void prune(Clock now) {
            for (String id : new ArrayList<>(leases.keySet()))
                if (!leases.get(id).valid(now, 0))
                    forget(id);
        }
    }
    private static final State SHARED = new State();
    private final Storage storage;
    private final Issuer issuer;
    private final Clock clock;
    private final State state;
    public PersonalProfiles(Context context) {
        this(new PersonalSecretStore(context.getApplicationContext()), new RstreamIssuer(), new Clock() {
            public long wall() {
                return System.currentTimeMillis() / 1000;
            }
            public long elapsed() {
                return SystemClock.elapsedRealtime() / 1000;
            }
        }, SHARED);
    }
    PersonalProfiles(Storage storage, Issuer issuer, Clock clock, State state) {
        this.storage = storage;
        this.issuer = issuer;
        this.clock = clock;
        this.state = state;
    }
    public static String errorCode(Exception e) {
        if (e instanceof CallTrialProfile.Invalid)
            return ((CallTrialProfile.Invalid) e).code;
        if (e instanceof RstreamIssuer.Failure)
            return ((RstreamIssuer.Failure) e).code;
        if (e instanceof InterruptedException)
            return "cancelled";
        return "invalid_profile";
    }
    private static CallTrialProfile.Invalid invalid(String reason) {
        return new CallTrialProfile.Invalid(reason);
    }
    private ProfileRegistry read() throws Exception {
        byte[] raw = null;
        try {
            raw = storage.read();
            ProfileRegistry data = ProfileRegistry.read(raw);
            if (data.migrated)
                write(data);
            return data;
        } catch (Exception e) {
            throw invalid("store_unavailable");
        } finally {
            if (raw != null)
                Arrays.fill(raw, (byte) 0);
        }
    }
    private void write(ProfileRegistry data) throws Exception {
        byte[] bytes = data.doc.toString().getBytes(StandardCharsets.UTF_8);
        try {
            storage.write(bytes);
        } catch (Exception e) {
            throw invalid("store_unavailable");
        } finally {
            Arrays.fill(bytes, (byte) 0);
        }
    }
    public List<Info> list() throws Exception {
        synchronized (state) {
            ProfileRegistry data = read();
            List<Info> info = new ArrayList<>(data.rows.length());
            for (int i = 0; i < data.rows.length(); i++)
                info.add(new Info(data.rows.getJSONObject(i), data.selected()));
            return Collections.unmodifiableList(info);
        }
    }
    public Info info() throws Exception {
        synchronized (state) {
            ProfileRegistry d = read();
            return new Info(d.rows.length() == 0 ? new JSONObject() : d.get(d.selected()), d.selected());
        }
    }
    public Info get(String id) throws Exception {
        synchronized (state) {
            ProfileRegistry d = read();
            return new Info(d.get(id), d.selected());
        }
    }
    private static String name(String n) throws Exception {
        if (n == null || n.trim().isEmpty() || n.trim().codePointCount(0, n.trim().length()) > 100
            || n.matches("(?s).*\\p{Cntrl}.*"))
            throw invalid("invalid_name");
        return n.trim();
    }
    private static String provider(String p) throws Exception {
        if (!Arrays.asList("rstream", "expressturn", "cloudflare", "xirsys", "generic").contains(p))
            throw invalid("unsupported_provider");
        return p;
    }
    public void select(String id) throws Exception {
        synchronized (state) {
            ProfileRegistry d = read();
            d.get(id);
            if (!d.selected().equals(id)) {
                d.doc.put("selected", id);
                write(d);
                state.selectionRevision++;
            }
        }
    }
    public void rename(String id, String newName) throws Exception {
        synchronized (state) {
            ProfileRegistry d = read();
            d.get(id).put("name", name(newName));
            write(d);
        }
    }
    public void delete(String id) throws Exception {
        synchronized (state) {
            ProfileRegistry d = read();
            boolean selected = d.selected().equals(id);
            d.remove(id);
            if (d.rows.length() == 0) {
                try {
                    storage.delete();
                } catch (Exception e) {
                    throw invalid("store_unavailable");
                }
            } else
                write(d);
            state.forget(id);
            if (selected)
                state.selectionRevision++;
        }
    }
    public void delete() throws Exception {
        synchronized (state) {
            ProfileRegistry d = read();
            if (d.rows.length() > 0)
                delete(d.selected());
            else
                state.selectionRevision++;
        }
    }
    private CallTrialProfile parse(byte[] raw, long issue, long now, boolean inspect) throws Exception {
        try {
            return CallTrialProfile.parse(raw, issue, now, inspect);
        } catch (CallTrialProfile.Invalid known) {
            throw known;
        } catch (Exception e) {
            throw invalid(issue > 0 ? "invalid_api_response" : "invalid_profile");
        }
    }
    private CallTrialProfile fromRow(JSONObject row, boolean inspect, long now) throws Exception {
        byte[] raw = row.getJSONObject("raw").toString().getBytes(StandardCharsets.UTF_8);
        try {
            return identified(parse(raw, 0, now, inspect), row);
        } finally {
            Arrays.fill(raw, (byte) 0);
        }
    }
    private CallTrialProfile identified(CallTrialProfile grant, JSONObject row) throws Exception {
        CallTrialProfile bound = grant.identified(row.getString("id"), row.getString("name"),
            row.getString("provider"), row.optLong("expiresAt", 0), row.optString("expirySource", "unknown"));
        grant.clear();
        return bound;
    }
    public String addImport(String n, String p, byte[] raw) throws Exception {
        return manual(null, n, p, "import", raw);
    }
    public void updateImport(String id, byte[] raw) throws Exception {
        manual(id, null, null, "import", raw);
    }
    public void saveImport(byte[] raw) throws Exception {
        addImport("Импортированный доступ", "generic", raw);
    }
    public String addExpress(String n, String server, String username, String password) throws Exception {
        return manual(null, n, "expressturn", "static", express(server, username, password));
    }
    public void updateExpress(String id, String server, String username, String password) throws Exception {
        manual(id, null, null, "static", express(server, username, password));
    }
    private static byte[] express(String server, String username, String password) throws Exception {
        if (server == null || server.trim().isEmpty())
            throw invalid("invalid_profile");
        String s = server.trim();
        if (s.regionMatches(true, 0, "turns:", 0, 6))
            throw invalid("tls_only");
        if (!s.regionMatches(true, 0, "turn:", 0, 5))
            s = "turn:" + s;
        return new JSONObject()
            .put("urls", s)
            .put("username", username)
            .put("credential", password)
            .toString()
            .getBytes(StandardCharsets.UTF_8);
    }
    private String manual(String id, String n, String p, String kind, byte[] raw) throws Exception {
        if (raw == null || raw.length < 1 || raw.length > 32768)
            throw invalid("invalid_profile");
        byte[] bytes = raw.clone();
        synchronized (state) {
            CallTrialProfile grant = null;
            try {
                ProfileRegistry d = read();
                JSONObject row = id == null ? ProfileRegistry.newRow(name(n), provider(p), kind) : d.get(id);
                if (!kind.equals(row.getString("kind")))
                    throw invalid("wrong_profile_type");
                grant = parse(bytes, 0, clock.wall(), true);
                if (kind.equals("static") && !grant.hasUdp)
                    throw invalid(grant.hasTls ? "tls_only" : "tcp_only");
                long oldLimit = 0;
                String oldSource = "unknown";
                if (id != null) {
                    CallTrialProfile old = fromRow(row, true, 0);
                    try {
                        if (old.sameCredential(grant)) {
                            oldLimit = old.expiresAt;
                            oldSource = old.expirySource;
                        }
                    } finally {
                        old.clear();
                    }
                }
                ProfileRegistry.metadata(row, grant);
                if (oldLimit > 0 && (grant.expiresAt == 0 || oldLimit < grant.expiresAt)) {
                    if (oldLimit <= clock.wall())
                        throw invalid("expired");
                    row.put("expiresAt", oldLimit).put("expirySource", oldSource);
                }
                row.put("raw", new JSONObject(new String(bytes, StandardCharsets.UTF_8)))
                    .put("config", UUID.randomUUID().toString());
                if (id == null)
                    d.add(row);
                write(d);
                if (id == null)
                    state.selectionRevision++;
                return row.getString("id");
            } finally {
                Arrays.fill(bytes, (byte) 0);
                if (grant != null)
                    grant.clear();
            }
        }
    }
    public String addRstream(String n, String project, String token, boolean byId) throws Exception {
        JSONObject row = ProfileRegistry.newRow(name(n), "rstream", "rstream");
        configure(row, project, token, byId);
        long rev;
        synchronized (state) {
            rev = state.selectionRevision;
        }
        synchronized (state.network(row.getString("id"))) {
            issue(row, rev, null, true).clear();
        }
        return row.getString("id");
    }
    public void updateRstream(String id, String project, String token, boolean byId) throws Exception {
        JSONObject row;
        long rev;
        String expected;
        synchronized (state) {
            row = read().get(id);
            if (!"rstream".equals(row.getString("kind")))
                throw invalid("wrong_profile_type");
            expected = row.getString("config");
            rev = state.selectionRevision;
        }
        configure(row, project, token, byId);
        row.put("config", UUID.randomUUID().toString());
        synchronized (state.network(id)) {
            issue(row, rev, expected, false).clear();
        }
    }
    private static void configure(JSONObject row, String project, String token, boolean byId)
        throws Exception {
        RstreamIssuer.endpoint(project, byId);
        if (token == null || !token.matches("[!-~]{1,8192}"))
            throw invalid("invalid_token");
        row.put("project", project).put("token", token).put("byId", byId);
    }
    public void saveRstream(String project, String token) throws Exception {
        saveRstream(project, token, false);
    }
    public void saveRstream(String project, String token, boolean byId) throws Exception {
        addRstream("rstream", project, token, byId);
    }
    public CallTrialProfile prepare(boolean forceRefresh) throws Exception {
        return prepare(null, forceRefresh);
    }
    public CallTrialProfile prepare(String id, boolean forceRefresh) throws Exception {
        long rev;
        String key, config;
        synchronized (state) {
            ProfileRegistry d = read();
            JSONObject row = d.get(id == null ? d.selected() : id);
            key = row.getString("id");
            if (!"rstream".equals(row.getString("kind"))) {
                CallTrialProfile profile = fromRow(row, false, clock.wall());
                if (profile.expiresAt > 0 && clock.wall() >= profile.expiresAt) {
                    profile.clear();
                    throw invalid("expired");
                }
                return profile;
            }
            rev = state.selectionRevision;
            config = row.getString("config");
        }
        synchronized (state.network(key)) {
            JSONObject row;
            synchronized (state) {
                if (rev != state.selectionRevision)
                    throw invalid("profile_changed");
                row = read().get(key);
                if (!config.equals(row.getString("config")))
                    throw invalid("profile_changed");
                state.prune(clock);
                Lease cached = state.leases.get(key);
                if (!forceRefresh && cached != null && cached.valid(clock, 60))
                    return identified(parse(cached.bytes, cached.issued, clock.wall(), false), row);
            }
            return issue(row, rev, config, false);
        }
    }
    private CallTrialProfile issue(JSONObject issuedRow, long rev, String expected, boolean add)
        throws Exception {
        String id = issuedRow.getString("id"), project = issuedRow.getString("project");
        boolean byId = issuedRow.getBoolean("byId");
        String scope = (byId ? "id/" : "endpoint/") + project;
        synchronized (state) {
            if (state.selectionRevision != rev)
                throw invalid("profile_changed");
            RstreamIssuer.Failure held = state.backoff.get(scope);
            if (held != null && clock.elapsed() < held.retryAfter)
                throw new RstreamIssuer.Failure(held.code, held.retryAfter - clock.elapsed());
            state.backoff.remove(scope);
        }
        long issuedAt = clock.wall(), start = clock.elapsed();
        byte[] raw;
        try {
            raw = issuer.fetch(project, byId, issuedRow.getString("token"));
        } catch (RstreamIssuer.Failure e) {
            synchronized (state) {
                if (e.retryAfter > 0)
                    state.backoff.put(
                        scope, new RstreamIssuer.Failure(e.code, clock.elapsed() + e.retryAfter));
                if (!add && expected.equals(issuedRow.getString("config"))
                    && (e.code.equals("api_401") || e.code.equals("api_403")))
                    state.forget(id);
            }
            throw e;
        }
        try {
            CallTrialProfile grant = parse(raw, issuedAt, clock.wall(), false);
            try {
                synchronized (state) {
                    if (state.selectionRevision != rev)
                        throw invalid("profile_changed");
                    ProfileRegistry d = read();
                    if (add)
                        d.add(issuedRow);
                    else {
                        int index;
                        try {
                            index = d.index(id);
                        } catch (CallTrialProfile.Invalid missing) {
                            throw invalid("profile_changed");
                        }
                        JSONObject current = d.rows.getJSONObject(index);
                        if (!expected.equals(current.getString("config")))
                            throw invalid("profile_changed");
                        issuedRow.put("name", current.getString("name"));
                        d.rows.put(index, issuedRow);
                    }
                    ProfileRegistry.metadata(issuedRow, grant);
                    write(d);
                    if (add)
                        state.selectionRevision++;
                    state.forget(id);
                    state.leases.put(id, new Lease(raw, issuedAt, start, grant.expiresAt));
                    return identified(grant, issuedRow);
                }
            } finally {
                grant.clear();
            }
        } finally {
            Arrays.fill(raw, (byte) 0);
        }
    }
}
