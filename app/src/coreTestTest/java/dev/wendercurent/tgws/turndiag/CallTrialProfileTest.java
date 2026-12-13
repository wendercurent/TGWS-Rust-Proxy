package dev.wendercurent.tgws.turndiag;

import static org.junit.Assert.*;

import java.nio.charset.StandardCharsets;
import org.json.*;
import org.junit.Test;

public class CallTrialProfileTest {
    private JSONObject row(String username, String credential, String... urls) throws Exception {
        return new JSONObject()
            .put("username", username)
            .put("credential", credential)
            .put("urls", new JSONArray(urls));
    }
    private JSONObject profile(JSONObject... entries) throws Exception {
        return new JSONObject().put("iceServers", new JSONArray(entries));
    }
    private CallTrialProfile parse(JSONObject doc) throws Exception {
        return CallTrialProfile.parse(doc.toString().getBytes(StandardCharsets.UTF_8));
    }
    private JSONObject grant(String host) throws Exception {
        return row("sample", "short-lived", "turn:" + host + ":3478?transport=udp",
            "turns:" + host + ":5349?transport=tcp");
    }
    @Test
    public void acceptsRstreamAndCloudflareWithExplicitUdp() throws Exception {
        for (String host : new String[] {CallTrialProfile.RSTREAM, CallTrialProfile.CLOUDFLARE}) {
            CallTrialProfile selection = parse(profile(grant(host)));
            assertEquals(host, selection.host);
            assertEquals(0, selection.expiresAt);
            assertEquals(host, selection.credential().name);
            selection.clear();
            assertEquals(
                "cleared", assertThrows(CallTrialProfile.Invalid.class, selection::credential).code);
        }
    }
    @Test
    public void acceptsSeparatedGrantsOnlyWithSameCredentials() throws Exception {
        String host = CallTrialProfile.CLOUDFLARE;
        JSONObject udp = row("sample", "pass", "turn:" + host + ":3478?transport=udp");
        JSONObject tls = row("sample", "pass", "turns:" + host + ":443");
        assertEquals(
            host, parse(profile(new JSONObject().put("urls", "stun:ignored.example"), udp, tls)).host);
        tls.put("credential", "unrelated");
        assertEquals("missing_udp_grant",
            assertThrows(CallTrialProfile.Invalid.class, () -> parse(profile(udp, tls))).code);
    }
    @Test
    public void tlsAndTcpCannotStandInForAnUdpRoute() throws Exception {
        for (JSONObject grant :
            new JSONObject[] {row("sample", "pass", "turns:" + CallTrialProfile.RSTREAM + ":5349"),
                row("sample", "pass", "turn:" + CallTrialProfile.RSTREAM + ":3478?transport=tcp",
                    "turns:" + CallTrialProfile.RSTREAM + ":5349")}) {
            assertThrows(CallTrialProfile.Invalid.class, () -> parse(profile(grant)));
        }
    }
    @Test
    public void checksAbsoluteTimeAndKeepsIssuerUsernamesOpaque() throws Exception {
        String host = CallTrialProfile.RSTREAM;
        for (Object expired : new Object[] {1L, 1000000000000L, "2001-01-01T00:00:00Z"}) {
            JSONObject doc = profile(grant(host)).put("expiresAt", expired);
            assertEquals("expired", assertThrows(CallTrialProfile.Invalid.class, () -> parse(doc)).code);
        }
        JSONObject past = grant(host).put("username", "1000000000:opaque");
        assertEquals(0, parse(profile(past)).expiresAt);
        JSONObject future = profile(grant(host)).put("expires_at", 4102444800L);
        assertEquals(4102444800L, parse(future).expiresAt);
        assertEquals("invalid_expiry",
            assertThrows(CallTrialProfile.Invalid.class, () -> parse(future.put("expiry", "later"))).code);
    }

    @Test
    public void acceptsRstreamGeneratorResponseWithoutNormalizingIt() throws Exception {
        String host = CallTrialProfile.RSTREAM;
        JSONObject raw = row("4102444800:sample", "short-lived", "turn:" + host + ":3478?transport=udp",
            "turn:" + host + ":3478?transport=tcp", "turns:" + host + ":5349?transport=tcp")
                             .put("ttl", 3600);
        CallTrialProfile selected = parse(raw);
        assertEquals(host, selected.host);
        assertEquals("4102444800:sample", selected.credential().user);
        assertEquals(0, selected.expiresAt);
        raw.put("username", "opaque");
        assertEquals(0, parse(raw).expiresAt);
        raw.put("expiresAt", 1000000000L);
        assertEquals("expired", assertThrows(CallTrialProfile.Invalid.class, () -> parse(raw)).code);
    }
    @Test
    public void refusesMalformedWrapperEvenWithValidRawCredentials() throws Exception {
        for (Object bad : new Object[] {JSONObject.NULL, "wrong", 1, new JSONArray().put(true),
                 new JSONArray(), new JSONObject()}) {
            JSONObject raw = grant(CallTrialProfile.RSTREAM).put("iceServers", bad);
            assertThrows(Exception.class, () -> parse(raw));
        }
    }
    @Test
    public void refusesMalformedUnwrappedGrant() throws Exception {
        for (JSONObject malformed :
            new JSONObject[] {new JSONObject(), new JSONObject().put("urls", true),
                grant(CallTrialProfile.RSTREAM).put("username", 123),
                grant(CallTrialProfile.RSTREAM).put("credential", JSONObject.NULL),
                grant(CallTrialProfile.RSTREAM).put("urls", new JSONArray().put(42)),
                grant("127.0.0.1")})
            assertThrows(Exception.class, () -> parse(malformed));
    }
    @Test
    public void importedPublicUdpUsesTheActualHostAndPort() throws Exception {
        for(String host:new String[]{"aws-eu-west-7.c.rstream.io","turn.team.example","1.1.1.1"}){
            CallTrialProfile selection =
                parse(row("opaque", "pass", "turn:" + host + ":49100?transport=udp"));
            assertEquals(host, selection.host);
            assertEquals(49100, selection.udpPort);
            assertEquals(49100, selection.credential().port);
        }
        assertEquals(3478, parse(row("opaque", "pass", "turn:turn.team.example")).udpPort);
        assertEquals("tls_only",
            assertThrows(
                CallTrialProfile.Invalid.class, () -> parse(row("u", "p", "turns:turn.team.example:443")))
                .code);
    }
    @Test
    public void disallowsNonPublicRelayAddressesAndAmbiguousUriComponents() throws Exception {
        for (String addr : new String[] {"0.0.0.0", "10.0.0.1", "127.0.0.1", "169.254.169.254", "172.16.0.2",
                 "192.168.10.1", "100.64.5.7", "198.18.0.1", "224.0.0.1", "203.0.113.1", "::1"}) {
            assertFalse(CallTrialProfile.publicRelayAddress(java.net.InetAddress.getByName(addr)));
        }
        assertTrue(CallTrialProfile.publicRelayAddress(java.net.InetAddress.getByName("1.1.1.1")));
        for (String addr : new String[] {"localhost", "127.0.0.1", "10.1.2.3", "machine.local",
                 "user@turn.team.example", "turn.team.example/path", "turn.team.example:0",
                 "turn.team.example:65536", "turn.team.example:#x"}) {
            assertThrows(Exception.class, () -> parse(row("u", "p", "turn:" + addr + "?transport=udp")));
        }
    }
    @Test
    public void relativeTtlRequiresAnIssueTimestampAndIsNeverBasedOnReimport() throws Exception {
        JSONObject raw = grant("edge.example").put("ttl", 60);
        assertEquals(0, parse(raw).expiresAt);
        raw.put("issuedAt", 4102444700L);
        assertEquals(4102444760L, parse(raw).expiresAt);
        raw.put("expiresAt", 4102444750L);
        assertEquals(4102444750L, parse(raw).expiresAt);
    }
}
