package dev.wendercurent.tgws.turndiag;

import static org.junit.Assert.*;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import org.junit.Test;

public class StunTest {
    private static byte[] hex(String value) {
        byte[] result = new byte[value.length() / 2];
        for (int i = 0; i < result.length; i++)
            result[i] = (byte) Integer.parseInt(value.substring(2 * i, 2 * i + 2), 16);
        return result;
    }

    @Test
    public void rfc5769Ipv4Response() throws Exception {
        byte[] wire = hex("0101003c2112a442b7e7a701bc34d686fa87dfae"
            + "8022000b7465737420766563746f7220002000080001a147e112a643"
            + "000800142b91f599fd9e90c38c7489f92af9ba53f06be7d780280004c07d4c96");
        Stun.Frame reply = new Stun.Frame(wire);
        reply.verify("VOkJxbRl1RmTxUk/WvJxBt".getBytes(StandardCharsets.US_ASCII), Stun.MI);
        assertArrayEquals(
            Stun.xorAddress(new byte[] {(byte) 192, 0, 2, 1}, 32853), reply.required(0x20));
        wire[wire.length - 1] ^= 1;
        assertThrows(IOException.class, () -> new Stun.Frame(wire));
    }

    @Test
    public void negotiatedSha256SignsWithSelectedDigest() throws Exception {
        Provider p =
            Provider.parse(("{\"iceServers\":{\"urls\":\"turns:local.test\",\"username\":\"test\","
                + "\"credential\":\"sample\"}}")
                               .getBytes(StandardCharsets.UTF_8));
        byte[] list = {0, 2, 0, 0, 0, 1, 0, 0};
        Stun.Builder challenge = new Stun.Builder(0x113)
                                     .add(0x14, "lab".getBytes(StandardCharsets.US_ASCII))
                                     .add(0x15, "obMatJos2gAAA".getBytes(StandardCharsets.US_ASCII));
        assertThrows(IOException.class, () -> new TurnAuth(p, new Stun.Frame(challenge.bytes())));
        TurnAuth auth = new TurnAuth(p, new Stun.Frame(challenge.add(0x8002, list).bytes()));
        byte[] expected = MessageDigest.getInstance("SHA-256").digest(
            "test:lab:sample".getBytes(StandardCharsets.US_ASCII));
        assertArrayEquals(expected, auth.key);
        Stun.Frame request = new Stun.Frame(auth.sign(new Stun.Builder(3)));
        request.verify(expected, Stun.MI256);
        assertArrayEquals(list, request.required(0x8002));
        assertArrayEquals(new byte[] {0, 2, 0, 0}, request.required(0x1d));
        request.raw[23] ^= 1;
        assertThrows(IOException.class, () -> request.verify(expected, Stun.MI256));
    }
}
