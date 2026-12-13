package dev.wendercurent.tgws.turndiag;

import static org.junit.Assert.*;
import org.junit.Test;
import java.util.Arrays;

public class TrialTest {
    static byte[] hex(String s) {
        byte[] b = new byte[s.length()/2];
        for (int i=0; i<b.length; i++) b[i] = (byte)Integer.parseInt(s.substring(i*2,i*2+2),16);
        return b;
    }
    static byte[] up() { return hex("c0000201cf08959aa00a01bb616263"); }
    static byte[] down() { return hex("959aa00a01bbc0000201cf08616263"); }

    @Test public void packetAndChecksumsMatchIndependentVector() throws Exception {
        byte[] ip = hex("4500001f0000400040114328c0000201959aa00acf0801bb000b730b616263");
        assertArrayEquals(up(), Datagram.fromTun(ip, ip.length));
        assertArrayEquals(ip, Datagram.packet(up()));
        ip[30] ^= 1;
        assertEquals("udp_checksum", assertThrows(Datagram.Stop.class, () -> Datagram.fromTun(ip,ip.length)).reason);
    }
    @Test public void captureOfTcpOrFragmentTriggersStopEvenWithoutPayload() throws Exception {
        byte[] ip = Datagram.packet(up());
        ip[9] = 6; fixIpChecksum(ip);
        assertEquals("tcp", assertThrows(Datagram.Stop.class, () -> Datagram.fromTun(ip,ip.length)).reason);
        ip[9] = 17; ip[6] = 0x20; fixIpChecksum(ip);
        assertEquals("fragment", assertThrows(Datagram.Stop.class, () -> Datagram.fromTun(ip,ip.length)).reason);
        ip[9] = 1; fixIpChecksum(ip);
        assertEquals("protocol", assertThrows(Datagram.Stop.class, () -> Datagram.fromTun(ip,ip.length)).reason);
    }
    @Test public void allowlistAndRouteBoundariesExcludeLocalAndForeign() throws Exception {
        assertEquals(9, Datagram.ROUTES.length);
        for (int a : new int[]{0x95649a00,0x959a9fff,0x959ab000,0x7f000001,0xc0a80101,0,0x08080808})
            assertFalse(Datagram.permitted(a));
        for (int a : new int[]{0x959aa000,0x959aafff,0x5b6c3800,0x5b69c1ff,0xb94c97ff})
            assertTrue(Datagram.permitted(a));
        byte[] alternate = up(); Datagram.address(alternate,6,0x08080808);
        byte[] ip = Datagram.packet(alternate);
        assertThrows(Datagram.Stop.class, () -> Datagram.fromTun(ip,ip.length));
    }
    @Test public void repliesRequirePreviouslySentTupleInReverse() throws Exception {
        TrialLimits l = new TrialLimits(0);
        assertEquals("reply", assertThrows(Datagram.Stop.class, () -> l.inbound(down(),0)).reason);
        l.outbound(up(),1); l.inbound(down(),2);
        for (int offset : new int[]{3,5,8,11}) {
            byte[] wrong = down(); wrong[offset] ^= 1;
            assertThrows(Datagram.Stop.class, () -> l.inbound(wrong,3));
        }
    }
    @Test public void idleAndUnansweredSessionHaveDifferentDeadlines() throws Exception {
        TrialLimits idle = new TrialLimits(100), active = new TrialLimits(100);
        idle.checkTime(105099);
        assertEquals("time", assertThrows(Datagram.Stop.class, () -> idle.checkTime(105100)).reason);
        active.outbound(up(),2123); active.checkTime(22122);
        assertEquals("no_reply", assertThrows(Datagram.Stop.class, () -> active.checkTime(22123)).reason);
        TrialLimits receiving = new TrialLimits(100); receiving.outbound(up(),2123); receiving.inbound(down(),2124);
        receiving.checkTime(50000);
        receiving.outbound(up(),50001); receiving.checkTime(70000);
        assertEquals("no_reply", assertThrows(Datagram.Stop.class, () -> receiving.checkTime(70001)).reason);
    }
    @Test public void maxDatagramAndByteLimitAreEnforced() throws Exception {
        byte[] f = Arrays.copyOf(up(),Datagram.TUPLE + 1472);
        byte[] packet = Datagram.packet(f);
        assertEquals(1500,packet.length); assertArrayEquals(f,Datagram.fromTun(packet,packet.length));
        assertThrows(Datagram.Stop.class, () -> Datagram.packet(new byte[f.length+1]));
        TrialLimits l = new TrialLimits(0);
        int n = 3*1024*1024 / 1472;
        for (int i=0;i<n;i++) l.outbound(f,1);
        assertEquals("quota",assertThrows(Datagram.Stop.class, () -> l.outbound(f,1)).reason);
    }
    @Test public void localSourcePortLimitIsSharedAcrossFlows() throws Exception {
        TrialLimits l = new TrialLimits(0);
        byte[] f = up();
        for (int i=0; i<8; i++) { Datagram.put(f,4,5000+i); l.outbound(f,1); }
        Datagram.put(f,4,6000);
        assertEquals("flows", assertThrows(Datagram.Stop.class, () -> l.outbound(f,1)).reason);
    }
    static void fixIpChecksum(byte[] b) {
        b[10] = b[11] = 0;
        int s = 0;
        for (int i=0; i<(b[0]&15)*4; i+=2) s += Datagram.word(b,i);
        while ((s >>> 16) != 0) s = (s & 65535) + (s >>> 16);
        Datagram.put(b,10,~s);
    }
    static String rejection(byte[] ip) {
        try { return Datagram.fromTun(ip,ip.length) == null ? "local_control" : "forward"; }
        catch (Datagram.Stop e) { return e.reason; }
    }
    @Test public void matchingUdpDiagnosticsIdentifyOnlyTheFailedField() throws Exception {
        byte[] ip = Datagram.packet(up());
        assertEquals("length", rejection(Arrays.copyOf(ip,19)));
        byte[] bad = ip.clone(); bad[0] = 0x44; assertEquals("ip_header",rejection(bad));
        bad = ip.clone(); bad[10] ^= 1; assertEquals("ip_checksum",rejection(bad));
        bad = ip.clone(); bad[15] ^= 1; fixIpChecksum(bad); assertEquals("local_source",rejection(bad));
        bad = ip.clone(); Datagram.address(bad,16,0x08080808); fixIpChecksum(bad);
        assertEquals("destination",rejection(bad));
        bad = ip.clone(); Datagram.put(bad,24,7); assertEquals("length",rejection(bad));
        bad = ip.clone(); Datagram.put(bad,22,0); assertEquals("udp_port",rejection(bad));
        bad = ip.clone(); bad[29] ^= 1; assertEquals("udp_checksum",rejection(bad));
    }
    @Test public void multicastOnlyControlIsDistinguishedFromGlobalTraffic() throws Exception {
        byte[] rs = new byte[48]; rs[0]=0x60; Datagram.put(rs,4,8); rs[6]=58; rs[7]=(byte)255;
        rs[24]=(byte)255; rs[25]=2; rs[39]=2; rs[40]=(byte)133;
        assertEquals("local_control",rejection(rs));
        rs[24]=0x20; assertEquals("ip_family",rejection(rs));
        rs[24]=(byte)255; rs[40]=1; assertEquals("ip_family",rejection(rs));
        byte[] igmp=Datagram.packet(up()); igmp[9]=2; igmp[8]=1; igmp[20]=0x22;
        Datagram.address(igmp,16,0xe0000016); fixIpChecksum(igmp);
        assertEquals("local_control",rejection(igmp));
        igmp[9]=6; Datagram.address(igmp,16,0x959aa001); fixIpChecksum(igmp);
        assertEquals("tcp",rejection(igmp));
    }

    @Test public void onlyRecognizedLocalControlCanBeSkippedAndOnlyWithinBudget() throws Exception {
        TrialLimits l = new TrialLimits(0);
        for (int i=0;i<32;i++) l.skipControl();
        assertEquals("control_limit", assertThrows(Datagram.Stop.class,l::skipControl).reason);
        assertTrue(l.aggregate(0).contains("skipped_control=32 rejected_tun=1"));
        l.rejectTun(); assertTrue(l.aggregate(1).contains("rejected_tun=2"));
    }

    @Test public void ipv6MulticastWithHopByHopHeaderIsNeverRelayed() throws Exception {
        byte[] mld = new byte[56];
        mld[0]=0x60; Datagram.put(mld,4,16); mld[6]=0; mld[7]=1;
        mld[24]=(byte)255; mld[25]=2; mld[39]=0x16; mld[40]=58; mld[41]=0; mld[48]=(byte)143;
        assertNull(Datagram.fromTun(mld,mld.length));
        mld[41]=6;
        assertEquals("ip_family",rejection(mld));
        Datagram.put(mld,4,40);
        assertEquals("length",rejection(mld));
    }

    @Test public void solicitedNodeDiscoveryFromUnspecifiedSourceIsLocalControl() throws Exception {
        byte[] ns = new byte[64]; ns[0]=0x60; Datagram.put(ns,4,24); ns[6]=58; ns[7]=(byte)255;
        ns[24]=(byte)255; ns[25]=2; ns[35]=1; ns[36]=(byte)255; ns[39]=7; ns[40]=(byte)135;
        assertNull(Datagram.fromTun(ns,ns.length));
        ns[36]=0; assertEquals("ip_family",rejection(ns));
    }
}
