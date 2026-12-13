package dev.wendercurent.tgws.turndiag;

import java.nio.charset.StandardCharsets;
import java.util.HashSet;
import java.util.Set;
import java.util.UUID;
import org.json.JSONArray;
import org.json.JSONObject;

/** Decrypted in-process view. Each mutation is committed by one AtomicFile replacement. */
@androidx.annotation.RequiresApi(26)
final class ProfileRegistry {
    final JSONObject doc;
    final JSONArray rows;
    final boolean migrated;
    private ProfileRegistry(JSONObject doc, boolean migrated) throws Exception {
        this.doc = doc;
        this.rows = doc.getJSONArray("profiles");
        this.migrated = migrated;
        Set<String> ids = new HashSet<>();
        for (int i = 0; i < rows.length(); i++) {
            JSONObject row = rows.getJSONObject(i);
            String id = row.getString("id");
            if (id.isEmpty() || !ids.add(id) || !row.has("kind") || !row.has("name") || !row.has("provider"))
                throw new CallTrialProfile.Invalid("store_unavailable");
        }
        String selection = selected();
        if (rows.length() == 0 ? !selection.isEmpty() : !ids.contains(selection))
            throw new CallTrialProfile.Invalid("store_unavailable");
    }
    static ProfileRegistry read(byte[] raw) throws Exception {
        JSONObject root = raw == null ? null : new JSONObject(new String(raw, StandardCharsets.UTF_8));
        if (root != null && root.getInt("version") == 2)
            return new ProfileRegistry(root, false);
        JSONObject v2 =
            new JSONObject().put("version", 2).put("selected", "").put("profiles", new JSONArray());
        if (root == null)
            return new ProfileRegistry(v2, false);
        if (root.getInt("version") != 1 || !root.has("id"))
            throw new CallTrialProfile.Invalid("store_unavailable");
        String kind = root.getString("kind");
        boolean managed = kind.equals("rstream");
        if (!managed && !kind.equals("import"))
            throw new CallTrialProfile.Invalid("store_unavailable");
        root.remove("version");
        root.put("provider", managed ? "rstream" : "generic")
            .put("name", managed ? "rstream" : "Импортированный доступ")
            .put("config", UUID.randomUUID().toString())
            .put("hasUdp", true)
            .put("hasTcp", false)
            .put("hasTls", false)
            .put("expirySource",
                root.optLong("expiresAt", 0) > 0 ? (managed ? "api_ttl" : "absolute") : "unknown");
        if (!managed) {
            long old = root.optLong("expiresAt", 0);
            byte[] data = root.getJSONObject("raw").toString().getBytes(StandardCharsets.UTF_8);
            CallTrialProfile p;
            try {
                p = CallTrialProfile.parse(data, 0, 0, true);
            } finally {
                java.util.Arrays.fill(data, (byte) 0);
            }
            try {
                metadata(root, p);
                if (old > 0 && (p.expiresAt == 0 || old < p.expiresAt))
                    root.put("expiresAt", old).put("expirySource", "absolute");
            } finally {
                p.clear();
            }
        }
        v2.getJSONArray("profiles").put(root);
        v2.put("selected", root.getString("id"));
        return new ProfileRegistry(v2, true);
    }
    static void metadata(JSONObject row, CallTrialProfile profile) throws Exception {
        row.put("host", profile.host)
            .put("udpPort", profile.udpPort)
            .put("expiresAt", profile.expiresAt)
            .put("expirySource", profile.expirySource)
            .put("hasUdp", profile.hasUdp)
            .put("hasTcp", profile.hasTcp)
            .put("hasTls", profile.hasTls);
    }
    static JSONObject newRow(String name, String provider, String kind) throws Exception {
        return new JSONObject()
            .put("id", UUID.randomUUID().toString())
            .put("name", name)
            .put("provider", provider)
            .put("kind", kind)
            .put("config", UUID.randomUUID().toString());
    }
    String selected() throws Exception {
        return doc.getString("selected");
    }
    int index(String id) throws Exception {
        for (int i = 0; i < rows.length(); i++)
            if (rows.getJSONObject(i).getString("id").equals(id))
                return i;
        throw new CallTrialProfile.Invalid("no_profile");
    }
    JSONObject get(String id) throws Exception {
        return rows.getJSONObject(index(id));
    }
    void add(JSONObject row) throws Exception {
        rows.put(row);
        doc.put("selected", row.getString("id"));
    }
    void remove(String id) throws Exception {
        int i = index(id);
        rows.remove(i);
        if (selected().equals(id))
            doc.put("selected",
                rows.length() == 0 ? "" : rows.getJSONObject(Math.min(i, rows.length() - 1)).getString("id"));
    }
}
