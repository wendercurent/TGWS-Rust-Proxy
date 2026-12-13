package dev.wendercurent.tgws.turndiag;

import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.Arrays;
import java.util.Base64;

@androidx.annotation.RequiresApi(26)
final class TurnAuth {
    private final byte[] user, realm, nonce, algorithms, selected;
    final byte[] key;
    final int integrity;
    TurnAuth(Provider p, Stun.Frame challenge) throws Exception {
        user = p.user.getBytes(StandardCharsets.US_ASCII);
        realm = challenge.required(0x14);
        nonce = challenge.required(0x15);
        Stun.need(realm.length > 0 && realm.length <= 512 && nonce.length > 0 && nonce.length <= 763);
        for (byte b : realm)
            Stun.need(b >= 32 && b <= 126);
        algorithms = challenge.attr(0x8002);
        String n = new String(nonce, StandardCharsets.US_ASCII);
        if (n.startsWith("obMatJos2")) {
            Stun.need(n.length() >= 13);
            byte[] flags = Base64.getDecoder().decode(n.substring(9, 13));
            Stun.need((flags[0] & 0x80) == 0 || algorithms != null);
        }
        int chosen = 1;
        if (algorithms != null) {
            chosen = 0;
            for (int i = 0; i < algorithms.length;) {
                Stun.need(i + 4 <= algorithms.length);
                int id = Stun.word(algorithms, i), len = Stun.word(algorithms, i + 2);
                i += 4 + ((len + 3) & ~3);
                Stun.need(i <= algorithms.length);
                if (chosen == 0 && len == 0 && (id == 1 || id == 2))
                    chosen = id;
            }
            Stun.need(chosen != 0);
        }
        selected = new byte[] {0, (byte) chosen, 0, 0};
        integrity = algorithms == null ? Stun.MI : Stun.MI256;
        MessageDigest digest = MessageDigest.getInstance(chosen == 2 ? "SHA-256" : "MD5");
        digest.update(user);
        digest.update((byte) ':');
        digest.update(realm);
        digest.update((byte) ':');
        key = digest.digest(p.password.getBytes(StandardCharsets.US_ASCII));
    }
    byte[] sign(Stun.Builder request) throws Exception {
        request.add(6, user).add(0x14, realm).add(0x15, nonce);
        if (algorithms != null)
            request.add(0x8002, algorithms).add(0x1d, selected);
        return request.sign(key, integrity);
    }
    void clear() {
        Arrays.fill(key, (byte) 0);
    }
}
