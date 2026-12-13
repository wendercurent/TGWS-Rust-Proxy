package dev.wendercurent.tgws.turndiag;

import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.util.Base64;
import org.json.JSONArray;
import org.json.JSONObject;

@androidx.annotation.RequiresApi(26)
final class Provider {
    final String name, dial, user, password;
    final int port;
    final byte[] ca;
    private Provider(URI uri, String dial, byte[] ca, String user, String password) {
        this.name = uri.getHost();
        this.port = uri.getPort() < 0 ? 5349 : uri.getPort();
        this.dial = dial == null ? name : dial;
        this.ca = ca;
        this.user = user;
        this.password = password;
    }

    static Provider forCall(String host, int port, String user, String password) throws Exception {
        if (!user.matches("[!-~]{1,512}") || !password.matches("[!-~]{1,1024}"))
            throw new CallTrialProfile.Invalid("invalid_profile");
        return new Provider(new URI("https", null, host, port, null, null, null), null, null, user, password);
    }

    static Provider parse(byte[] bytes) throws Exception {
        if (bytes.length == 0 || bytes.length > 32768)
            throw new IllegalArgumentException();
        JSONObject json = new JSONObject(new String(bytes, StandardCharsets.UTF_8));
        JSONObject lab = json.has("tgwsLab") ? json.getJSONObject("tgwsLab") : null;
        boolean rstreamDownload = !json.has("iceServers");
        if ((rstreamDownload && lab != null) || (!rstreamDownload && json.has("urls")))
            throw new IllegalArgumentException();
        String dial = null;
        byte[] ca = null;
        if (lab != null) {
            dial = lab.getString("connectAddress");
            if (!privateAddress(dial))
                throw new IllegalArgumentException();
            ca = Base64.getDecoder().decode(lab.getString("caDerBase64"));
            if (ca.length == 0 || ca.length > 8192)
                throw new IllegalArgumentException();
        }
        Object entries = rstreamDownload ? json : json.get("iceServers");
        JSONArray servers =
            entries instanceof JSONArray ? (JSONArray) entries : new JSONArray().put(entries);
        Provider selected = null;
        for (int i = 0; i < servers.length(); i++) {
            JSONObject server = servers.getJSONObject(i);
            Object urls = server.get("urls");
            JSONArray list = urls instanceof JSONArray ? (JSONArray) urls : new JSONArray().put(urls);
            for (int k = 0; k < list.length(); k++) {
                String value = list.getString(k);
                if (rstreamDownload && !value.equalsIgnoreCase("turns:aws-global-1.c.rstream.io:5349?transport=tcp"))
                    continue;
                URI uri = turnsUrl(value);
                if (uri == null)
                    continue;
                if (!(server.opt("username") instanceof String)
                    || !(server.opt("credential") instanceof String))
                    continue;
                String user = server.getString("username"), password = server.getString("credential");
                // The diagnostic supports issued printable ASCII credentials.
                if (!user.matches("[!-~]{1,512}") || !password.matches("[!-~]{1,1024}"))
                    continue;
                Provider p = new Provider(uri, dial, ca, user, password);
                if (selected == null || (selected.port != 443 && p.port == 443))
                    selected = p;
            }
        }
        if (selected == null)
            throw new IllegalArgumentException();
        return selected;
    }

    private static URI turnsUrl(String value) {
        if (!value.regionMatches(true, 0, "turns:", 0, 6))
            return null;
        try {
            URI u = new URI("https://" + value.substring(6));
            if (u.getHost() == null || !u.getHost().matches("[A-Za-z0-9][A-Za-z0-9.-]{0,251}")
                || u.getUserInfo() != null || !u.getRawPath().isEmpty() || u.getFragment() != null
                || u.getPort() == 0 || u.getPort() > 65535)
                return null;
            return u.getRawQuery() == null || u.getRawQuery().equalsIgnoreCase("transport=tcp") ? u
                                                                                                : null;
        } catch (Exception e) {
            return null;
        }
    }

    private static boolean privateAddress(String s) {
        String[] parts = s.split("\\.", -1);
        if (parts.length != 4)
            return false;
        int[] a = new int[4];
        for (int i = 0; i < 4; i++) {
            if (!parts[i].matches("0|[1-9][0-9]{0,2}"))
                return false;
            a[i] = Integer.parseInt(parts[i]);
            if (a[i] > 255)
                return false;
        }
        return a[0] == 127 || a[0] == 10 || (a[0] == 172 && a[1] >= 16 && a[1] <= 31)
            || (a[0] == 192 && a[1] == 168);
    }
}
