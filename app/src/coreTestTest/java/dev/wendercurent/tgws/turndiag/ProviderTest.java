package dev.wendercurent.tgws.turndiag;

import static org.junit.Assert.*;

import java.nio.charset.StandardCharsets;
import org.junit.Test;

public class ProviderTest {
    private Provider parse(String servers) throws Exception {
        return Provider.parse(("{\"iceServers\":" + servers + "}").getBytes(StandardCharsets.UTF_8));
    }
    @Test
    public void acceptsCloudflareListsAndUsesCredentialsOfSelectedTlsEntry() throws Exception {
        Provider p = parse("[{\"urls\":[\"stun:stun.cloudflare.com:3478\"]},"
            + "{\"urls\":[\"turn:turn.cloudflare.com:3478?transport=udp\",\"turns:turn.cloudflare.com:"
            + "5349?transport=tcp\"],\"username\":\"a\",\"credential\":\"first\"},"
            + "{\"urls\":\"turns:turn.cloudflare.com:443\",\"username\":\"b\",\"credential\":\"second\"}"
            + "]");
        assertEquals(443, p.port);
        assertEquals("turn.cloudflare.com", p.name);
        assertEquals("b", p.user);
        assertEquals("second", p.password);
        assertNull(p.ca);
    }
    @Test
    public void acceptsSingleLegacyObjectAndDefaultTlsPort() throws Exception {
        Provider p =
            parse("{\"urls\":\"turns:relay.example.test\",\"username\":\"u\",\"credential\":\"p\"}");
        assertEquals(5349, p.port);
    }
    @Test
    public void rejectsPlainUdpAndEmbeddedUserinfo() {
        for (String url : new String[] {"turn:host:443?transport=tcp", "turns:host:443?transport=udp",
                 "turns:user@host:443", "turns:host:443/path"}) {
            assertThrows(Exception.class,
                () -> parse("{\"urls\":\"" + url + "\",\"username\":\"u\",\"credential\":\"p\"}"));
        }
    }

    @Test
    public void opensRstreamDownloadWithSystemTrust() throws Exception {
        String json = "{\"username\":\"fixture\",\"credential\":\"sample\",\"urls\":["
            + "\"turn:aws-global-1.c.rstream.io:3478?transport=udp\","
            + "\"turns:aws-global-1.c.rstream.io:5349?transport=tcp\"],\"ttl\":3600}";
        Provider provider = Provider.parse(json.getBytes(StandardCharsets.UTF_8));
        assertEquals("aws-global-1.c.rstream.io", provider.name);
        assertEquals(provider.name, provider.dial);
        assertEquals(5349, provider.port);
        assertEquals("fixture", provider.user);
        assertNull(provider.ca);
        for (String url : new String[] {"turn:aws-global-1.c.rstream.io:5349?transport=tcp",
                "turns:aws-global-1.c.rstream.io:5349?transport=udp",
                "turns:other.example:5349?transport=tcp","turns:aws-global-1.c.rstream.io:443?transport=tcp"}) {
            String bad = json.replace("turns:aws-global-1.c.rstream.io:5349?transport=tcp", url);
            assertThrows(Exception.class, () -> Provider.parse(bad.getBytes(StandardCharsets.UTF_8)));
        }
        String labOverride = json.replace("\"ttl\":3600", "\"tgwsLab\":{\"connectAddress\":\"127.0.0.1\",\"caDerBase64\":\"AQ==\"}");
        assertThrows(Exception.class, () -> Provider.parse(labOverride.getBytes(StandardCharsets.UTF_8)));
    }
}
