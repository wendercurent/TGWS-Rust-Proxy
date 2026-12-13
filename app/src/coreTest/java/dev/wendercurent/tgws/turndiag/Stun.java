package dev.wendercurent.tgws.turndiag;

import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.IOException;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.zip.CRC32;
import javax.crypto.Mac;
import javax.crypto.spec.SecretKeySpec;

final class Stun {
    static final int COOKIE = 0x2112a442, MI = 0x0008, MI256 = 0x001c, FP = 0x8028, MAX = 8192;
    private static final SecureRandom RANDOM = new SecureRandom();
    static byte[] tx() {
        byte[] id = new byte[12];
        RANDOM.nextBytes(id);
        return id;
    }
    static void need(boolean valid) throws IOException {
        if (!valid)
            throw new IOException("invalid STUN");
    }
    static int word(byte[] d, int i) {
        return ((d[i] & 255) << 8) | (d[i + 1] & 255);
    }
    static int integer(byte[] d, int i) {
        return (word(d, i) << 16) | word(d, i + 2);
    }
    static void put(byte[] d, int i, int value) {
        d[i] = (byte) (value >>> 8);
        d[i + 1] = (byte) value;
    }
    static byte[] u32(int value) {
        return new byte[] {
            (byte) (value >>> 24), (byte) (value >>> 16), (byte) (value >>> 8), (byte) value};
    }

    static final class Builder {
        final int type;
        final byte[] id = tx();
        final ByteArrayOutputStream attrs = new ByteArrayOutputStream();
        Builder(int type) {
            this.type = type;
        }
        Builder add(int kind, byte[] value) {
            attrs.write(kind >>> 8);
            attrs.write(kind);
            attrs.write(value.length >>> 8);
            attrs.write(value.length);
            attrs.write(value, 0, value.length);
            for (int i = value.length; (i & 3) != 0; i++)
                attrs.write(0);
            return this;
        }
        byte[] bytes() {
            byte[] data = new byte[20 + attrs.size()];
            put(data, 0, type);
            put(data, 2, attrs.size());
            System.arraycopy(u32(COOKIE), 0, data, 4, 4);
            System.arraycopy(id, 0, data, 8, 12);
            System.arraycopy(attrs.toByteArray(), 0, data, 20, attrs.size());
            return data;
        }
        byte[] sign(byte[] key, int kind) throws Exception {
            byte[] prefix = bytes();
            int size = kind == MI256 ? 32 : 20;
            put(prefix, 2, prefix.length - 20 + 4 + size);
            return add(kind, hmac(key, kind, prefix)).bytes();
        }
    }

    private static byte[] hmac(byte[] key, int kind, byte[] prefix) throws Exception {
        String algorithm = kind == MI256 ? "HmacSHA256" : "HmacSHA1";
        Mac mac = Mac.getInstance(algorithm);
        mac.init(new SecretKeySpec(key, algorithm));
        return mac.doFinal(prefix);
    }

    static byte[] fingerprint(byte[] wire) {
        byte[] framed = Arrays.copyOf(wire, wire.length + 8);
        put(framed, 2, framed.length - 20);
        put(framed, wire.length, FP);
        put(framed, wire.length + 2, 4);
        CRC32 crc = new CRC32();
        crc.update(framed, 0, wire.length);
        System.arraycopy(u32((int) crc.getValue() ^ 0x5354554e), 0, framed, wire.length + 4, 4);
        return framed;
    }

    static final class ServerError extends IOException {
        final String code;
        ServerError(int value, boolean integrityVerified) {
            code = (integrityVerified ? "signed_turn_" : "unsigned_turn_") + value;
        }
    }

    static final class FrameTimeout extends IOException {
        final boolean partial;
        FrameTimeout(boolean partial) {
            this.partial = partial;
        }
    }

    static String failureCode(Exception error) {
        if (error instanceof ServerError)
            return ((ServerError) error).code;
        if (error instanceof FrameTimeout)
            return ((FrameTimeout) error).partial ? "timeout_partial_frame" : "timeout_no_frame";
        return error.getClass().getSimpleName();
    }

    static final class Frame {
        final byte[] raw;
        final int type;
        final ArrayList<Integer> offsets = new ArrayList<>();
        Frame(byte[] data) throws IOException {
            need(data.length >= 20 && data.length <= MAX && (data[0] & 0xc0) == 0
                && integer(data, 4) == COOKIE && word(data, 2) == data.length - 20
                && (data.length & 3) == 0);
            raw = data;
            type = word(raw, 0);
            for (int i = 20; i < raw.length;) {
                need(i + 4 <= raw.length);
                int length = word(raw, i + 2), next = i + 4 + ((length + 3) & ~3);
                need(next <= raw.length);
                offsets.add(i);
                if (word(raw, i) == FP) {
                    need(length == 4 && next == raw.length);
                    CRC32 crc = new CRC32();
                    crc.update(raw, 0, i);
                    need(((int) crc.getValue() ^ 0x5354554e) == integer(raw, i + 4));
                }
                i = next;
            }
        }
        int index(int kind) throws IOException {
            int found = -1;
            for (int offset : offsets)
                if (word(raw, offset) == kind) {
                    need(found < 0);
                    found = offset;
                }
            return found;
        }
        byte[] attr(int kind) throws IOException {
            int i = index(kind);
            return i < 0 ? null : Arrays.copyOfRange(raw, i + 4, i + 4 + word(raw, i + 2));
        }
        byte[] required(int kind) throws IOException {
            byte[] v = attr(kind);
            need(v != null);
            return v;
        }
        boolean matches(byte[] id) {
            return Arrays.equals(id, Arrays.copyOfRange(raw, 8, 20));
        }
        int error() throws IOException {
            byte[] err = required(9);
            need(err.length >= 4 && (err[2] & 7) >= 3 && (err[2] & 7) <= 6 && (err[3] & 255) <= 99);
            return (err[2] & 7) * 100 + (err[3] & 255);
        }
        void verify(byte[] key, int kind) throws Exception {
            int at = index(kind), size = kind == MI256 ? 32 : 20;
            need(at >= 0 && word(raw, at + 2) == size);
            for (int off : offsets)
                if (off > at)
                    need(word(raw, off) == FP);
            byte[] prefix = Arrays.copyOf(raw, at);
            put(prefix, 2, at + 4 + size - 20);
            need(MessageDigest.isEqual(hmac(key, kind, prefix), attr(kind)));
        }
    }

    static Frame read(DataInputStream input) throws IOException {
        byte[] header = new byte[20];
        boolean partial = false;
        try {
            header[0] = input.readByte();
            partial = true;
            input.readFully(header, 1, 19);
            int size = 20 + word(header, 2);
            need(size <= MAX && (size & 3) == 0 && integer(header, 4) == COOKIE);
            byte[] data = Arrays.copyOf(header, size);
            input.readFully(data, 20, size - 20);
            return new Frame(data);
        } catch (java.net.SocketTimeoutException timeout) {
            throw new FrameTimeout(partial);
        }
    }

    static byte[] xorAddress(byte[] ip, int port) {
        byte[] a = new byte[8];
        a[1] = 1;
        put(a, 2, port ^ (COOKIE >>> 16));
        byte[] mask = u32(COOKIE);
        for (int i = 0; i < 4; i++)
            a[4 + i] = (byte) (ip[i] ^ mask[i]);
        return a;
    }
    static void validateV4Endpoint(byte[] a) throws IOException {
        need(a.length == 8 && a[1] == 1 && (word(a, 2) ^ (COOKIE >>> 16)) != 0
            && integer(a, 4) != COOKIE);
    }
    private Stun() {}
}
