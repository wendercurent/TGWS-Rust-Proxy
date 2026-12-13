package dev.wendercurent.tgws.turndiag;

import java.io.IOException;

@androidx.annotation.RequiresApi(26)
final class Datagram {
    static final int MTU = 1500;
    static final int MAX_PAYLOAD = MTU - 28;
    static final int TUPLE = 12;
    static final int LOCAL = 0xc0000201; // 192.0.2.1/32, scoped to this TUN.
    static final String[] ROUTES = {
        "91.108.56.0/22", "91.108.4.0/22", "91.108.8.0/22", "91.108.16.0/22",
        "91.108.12.0/22", "149.154.160.0/20", "91.105.192.0/23",
        "91.108.20.0/22", "185.76.151.0/24"
    };
    private static final int[] networks = new int[ROUTES.length], masks = new int[ROUTES.length];
    static {
        for (int i = 0; i < ROUTES.length; i++) {
            String[] parts = ROUTES[i].split("/");
            int network = 0;
            for (String octet : parts[0].split("\\.")) network = network << 8 | Integer.parseInt(octet);
            networks[i] = network;
            masks[i] = -1 << (32 - Integer.parseInt(parts[1]));
        }
    }

    static boolean permitted(int address) {
        for (int i = 0; i < networks.length; i++) if ((address & masks[i]) == networks[i]) return true;
        return false;
    }

    static final class Stop extends IOException {
        final String reason;
        Stop(String reason) { super(reason); this.reason = reason; }
    }

    static int word(byte[] b, int off) { return ((b[off] & 255) << 8) | (b[off+1] & 255); }
    static int address(byte[] b, int off) { return word(b, off) << 16 | word(b, off+2); }
    static void put(byte[] b, int off, int v) { b[off] = (byte)(v >>> 8); b[off+1] = (byte)v; }
    static void address(byte[] b, int off, int v) { put(b, off, v >>> 16); put(b, off+2, v); }

    private static int sum(byte[] b, int start, int end) {
        int s = 0;
        while (start + 1 < end) { s += word(b, start); start += 2; }
        if (start < end) s += (b[start] & 255) << 8;
        return s;
    }
    private static int checksum(int sum) {
        while ((sum >>> 16) != 0) sum = (sum & 65535) + (sum >>> 16);
        return (~sum) & 65535;
    }
    private static int udpChecksum(byte[] b, int h, int n) {
        return checksum(sum(b, 12, 20) + 17 + n - h + sum(b, h, n));
    }
    // Android can generate link-local control traffic while bringing up the TUN.
    // These destination/protocol combinations cannot be Telegram UDP media or TCP signaling.
    private static boolean multicastGroup(byte[] ip, int last) {
        for (int i = 26; i < 39; i++) if (ip[i] != 0) return false;
        return (ip[39] & 255) == last;
    }
    private static boolean solicitedNode(byte[] ip) {
        for (int i = 26; i <= 34; i++) if (ip[i] != 0) return false;
        return ip[35] == 1 && (ip[36] & 255) == 255;
    }
    private static boolean localV6Control(byte[] ip, int n) {
        if (ip[24] != (byte)0xff || ip[25] != 2) return false;
        int proto = ip[6] & 255, off = 40;
        if (proto == 0) { // Optional hop-by-hop header preceding MLD.
            if (off + 8 > n) return false;
            proto = ip[off] & 255;
            off += ((ip[off+1] & 255) + 1) * 8;
        }
        if (proto != 58 || off + 8 > n || ip[off+1] != 0) return false;
        int type = ip[off] & 255, ttl = ip[7] & 255, len = n - off;
        if (ttl == 1) return ((type == 130 || type == 131) && len >= 24)
                || (type == 132 && len >= 24 && multicastGroup(ip,2))
                || (type == 143 && multicastGroup(ip,0x16));
        if (ttl != 255) return false;
        switch (type) {
            case 133: return multicastGroup(ip,2);
            case 134: return len >= 16 && multicastGroup(ip,1);
            case 135: return len >= 24 && solicitedNode(ip);
            case 136: return len >= 24 && multicastGroup(ip,1);
            default: return false;
        }
    }
    private static boolean localIgmp(byte[] ip, int h, int n) {
        if (ip[9] != 2 || ip[8] != 1 || (ip[16] & 0xf0) != 0xe0 || n-h < 8
                || (word(ip, 6) & 0xbfff) != 0) return false;
        int type = ip[h] & 255;
        return type == 0x11 || type == 0x12 || type == 0x16 || type == 0x17 || type == 0x22;
    }
    // null means the datagram was consumed locally and must never reach TURN.
    static byte[] fromTun(byte[] ip, int n) throws Stop { return fromTun(ip,n,null); }
    static byte[] fromTun(byte[] ip, int n, TrialLimits limits) throws Stop {
        if (n < 20 || n > MTU || n > ip.length) throw new Stop("length");
        int version = (ip[0] & 255) >>> 4;
        if (version == 6) {
            if (n < 40 || word(ip, 4) != n-40) throw new Stop("length");
            if (localV6Control(ip,n)) return null;
            throw new Stop("ip_family");
        }
        if (version != 4) throw new Stop("ip_family");
        int h = (ip[0] & 15) * 4;
        if (h < 20 || h > n || ip[8] == 0) throw new Stop("ip_header");
        if (word(ip, 2) != n) throw new Stop("length");
        if (checksum(sum(ip, 0, h)) != 0) throw new Stop("ip_checksum");
        if (localIgmp(ip,h,n)) return null;
        if (!permitted(address(ip, 16))) throw new Stop("destination");
        int protocol=ip[9]&255;
        if(limits!=null) limits.classify(protocol,protocol==1 && n>h ? ip[h]&255 : -1);
        if(protocol==1 && limits!=null && localPortUnreachable(ip,h,n,limits)) { limits.icmp(); return null; }
        if (protocol == 1) throw new Stop("protocol");
        if (protocol == 6) throw new Stop("tcp");
        if ((word(ip, 6) & 0xbfff) != 0) throw new Stop("fragment");
        if (address(ip, 12) != LOCAL) throw new Stop("local_source");
        if (protocol != 17) {
            if (n == h) throw new Stop("length");
            if (limits == null) throw new Stop("protocol");
            limits.otherProtocol(protocol, System.nanoTime() / 1_000_000L);
            return null;
        }
        if (h + 8 >= n || word(ip, h+4) != n-h) throw new Stop("length");
        if (word(ip, h) == 0 || word(ip, h+2) == 0) throw new Stop("udp_port");
        if (word(ip, h+6) != 0 && udpChecksum(ip, h, n) != 0) throw new Stop("udp_checksum");
        byte[] frame = new byte[TUPLE + n - h - 8];
        System.arraycopy(ip, 12, frame, 0, 4);
        put(frame, 4, word(ip, h));
        System.arraycopy(ip, 16, frame, 6, 4);
        put(frame, 10, word(ip, h+2));
        System.arraycopy(ip, h+8, frame, TUPLE, n-h-8);
        return frame;
    }
    // A local closed UDP socket can generate ICMPv4 Destination Unreachable/Port
    // Unreachable in response to our injected packet. Require its exact reverse tuple.
    private static boolean localPortUnreachable(byte[] ip,int h,int n,TrialLimits limits) {
        int inner=h+8;
        if (address(ip,12)!=LOCAL || (word(ip,6)&0xbfff)!=0 || n<inner+28
                || ip[h]!=3 || ip[h+1]!=3 || checksum(sum(ip,h,n))!=0 || (ip[inner]&255)>>>4!=4) return false;
        int ih=(ip[inner]&15)*4, udp=inner+ih;
        if(ih<20 || udp+8>n || ip[inner+9]!=17 || (word(ip,inner+6)&0xbfff)!=0
                || checksum(sum(ip,inner,udp))!=0 || address(ip,inner+12)!=address(ip,16)
                || address(ip,inner+16)!=LOCAL || word(ip,udp+4)<8
                || word(ip,inner+2)!=ih+word(ip,udp+4) || n-inner>word(ip,inner+2)) return false;
        return limits.knows(flowKey(address(ip,inner+12),word(ip,udp+2),word(ip,udp)));
    }
    static byte[] packet(byte[] frame) throws Stop {
        if (frame.length <= TUPLE || frame.length > TUPLE + MAX_PAYLOAD
                || word(frame, 4) == 0 || word(frame, 10) == 0) throw new Stop("reply");
        byte[] ip = new byte[frame.length - TUPLE + 28];
        ip[0] = 0x45; put(ip, 2, ip.length); put(ip, 6, 0x4000); ip[8] = 64; ip[9] = 17;
        System.arraycopy(frame, 0, ip, 12, 4);
        System.arraycopy(frame, 6, ip, 16, 4);
        put(ip, 10, checksum(sum(ip, 0, 20)));
        put(ip, 20, word(frame, 4)); put(ip, 22, word(frame, 10)); put(ip, 24, ip.length-20);
        System.arraycopy(frame, TUPLE, ip, 28, frame.length-TUPLE);
        int check = udpChecksum(ip, 20, ip.length);
        put(ip, 26, check == 0 ? 65535 : check);
        return ip;
    }
    // Source IP of the phone is fixed; this key uniquely identifies the permitted two-way UDP flow.
    static long flowKey(int peer, int localPort, int peerPort) {
        return ((peer & 0xffffffffL) << 32) | ((long)localPort << 16) | peerPort;
    }
    private Datagram() {}
}
