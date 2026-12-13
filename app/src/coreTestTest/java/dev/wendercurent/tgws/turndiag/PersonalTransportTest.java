package dev.wendercurent.tgws.turndiag;

import static org.junit.Assert.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.Arrays;
import java.util.concurrent.*;
import java.util.concurrent.atomic.*;
import org.junit.Test;

/** All TURN packets in this fixture go to a datagram socket on IPv4 loopback. */
public class PersonalTransportTest {
    @Test public void ordinaryTrafficContinuesBeyondTrialLimitsAndKeepsUnansweredSafeguard() throws Exception {
        TrialLimits stats=new TrialLimits(0,true);
        byte[] up=Arrays.copyOf(TrialTest.up(),1312), down=Arrays.copyOf(TrialTest.down(),1312);
        for(int i=0;i<1600;i++){
            long now=i*260L;
            stats.outbound(up,now);
            stats.inbound(down,now);
        }
        assertTrue(stats.tx()+stats.rx()>TrialLimits.MAX_BYTES);
        assertEquals(84,stats.pairedWindows());
        assertEquals(84,stats.longestPairRun());
        stats.checkTime(600000);
        stats.outbound(up,600001);
        assertEquals("no_reply",assertThrows(Datagram.Stop.class,()->stats.checkTime(620001)).reason);
    }

    @Test public void idleSourceSlotsAreReusedAcrossCalls() throws Exception {
        TrialLimits s=new TrialLimits(0,true);
        byte[] up=TrialTest.up(),down=TrialTest.down();
        for(int i=0;i<16;i++){
            long time=i*125000L;
            Datagram.put(up,4,5000+i); Datagram.put(down,10,5000+i);
            s.outbound(up,time); s.inbound(down,time);
        }
        for(int i=0;i<40;i++) s.skipControl();
        assertTrue(s.aggregate(2000000).contains("skipped_control=40"));
    }

    static byte[] portUnreachable(byte[] quoted) {
        byte[] packet=new byte[28+quoted.length];
        packet[0]=0x45;packet[8]=64;packet[9]=1;
        Datagram.put(packet,2,packet.length);Datagram.address(packet,12,Datagram.LOCAL);
        Datagram.address(packet,16,Datagram.address(quoted,12));
        packet[20]=3;packet[21]=3;
        System.arraycopy(quoted,0,packet,28,quoted.length);
        int sum=0;
        for(int i=20;i<packet.length;i+=2)
            sum+=((packet[i]&255)<<8)+(i+1<packet.length?(packet[i+1]&255):0);
        while((sum>>>16)!=0) sum=(sum&65535)+(sum>>>16);
        Datagram.put(packet,22,~sum);TrialTest.fixIpChecksum(packet);
        return packet;
    }

    @Test public void localIcmpMustQuoteAnActualReverseScopedTuple() throws Exception {
        TrialLimits limits=new TrialLimits(0,true);limits.outbound(TrialTest.up(),1);
        byte[] control=portUnreachable(Datagram.packet(TrialTest.down()));
        assertNull(Datagram.fromTun(control,control.length,limits));
        assertTrue(limits.aggregate(4).contains("ip_protocol=1 icmp_type=3 icmp_port_unreachable=1"));
        TrialLimits empty=new TrialLimits(0,true);
        assertEquals("protocol",assertThrows(Datagram.Stop.class,()->Datagram.fromTun(control,control.length,empty)).reason);
        control[22]^=1;
        assertEquals("protocol",assertThrows(Datagram.Stop.class,()->Datagram.fromTun(control,control.length,limits)).reason);
    }

    private static byte[] scopedProtocol(int protocol) throws Exception {
        byte[] ip=Datagram.packet(TrialTest.up());
        ip[9]=(byte)protocol;
        TrialTest.fixIpChecksum(ip);
        return ip;
    }

    @Test public void isolatedOtherProtocolIsCountedAndUdpContinues() throws Exception {
        TrialLimits policy=new TrialLimits(0,true);
        byte[] other=scopedProtocol(253), udp=Datagram.packet(TrialTest.up());
        assertNull(Datagram.fromTun(other,other.length,policy));
        policy.skipControl();
        assertArrayEquals(TrialTest.up(),Datagram.fromTun(udp,udp.length,policy));
        policy.outbound(TrialTest.up(),100); policy.inbound(TrialTest.down(),101);
        assertNull(Datagram.fromTun(other,other.length,policy)); policy.skipControl();
        assertNull(Datagram.fromTun(other,other.length,policy)); policy.skipControl();
        assertEquals("protocol",assertThrows(Datagram.Stop.class,
            ()->Datagram.fromTun(other,other.length,policy)).reason);
        assertTrue(policy.aggregate(102).contains("ignored_other_ipv4=3"));
        assertTrue(policy.aggregate(102).contains("skipped_control=0 rejected_tun=1"));
        assertEquals(3L,policy.rx());
    }

    @Test public void personalToleranceDoesNotRelaxScopeFragmentTcpIcmpOrTrial() throws Exception {
        TrialLimits personal=new TrialLimits(0,true);
        byte[] src=scopedProtocol(253);Datagram.address(src,12,0xc000027f);TrialTest.fixIpChecksum(src);
        assertEquals("local_source",assertThrows(Datagram.Stop.class,()->Datagram.fromTun(src,src.length,personal)).reason);
        byte[] dst=scopedProtocol(253);Datagram.address(dst,16,0xc6336401);TrialTest.fixIpChecksum(dst);
        assertEquals("destination",assertThrows(Datagram.Stop.class,()->Datagram.fromTun(dst,dst.length,personal)).reason);
        byte[] fragment=scopedProtocol(253);fragment[6]=0x20;TrialTest.fixIpChecksum(fragment);
        assertEquals("fragment",assertThrows(Datagram.Stop.class,()->Datagram.fromTun(fragment,fragment.length,personal)).reason);
        byte[] tcp=scopedProtocol(6), icmp=scopedProtocol(1), other=scopedProtocol(253);
        assertEquals("tcp",assertThrows(Datagram.Stop.class,()->Datagram.fromTun(tcp,tcp.length,personal)).reason);
        assertEquals("protocol",assertThrows(Datagram.Stop.class,()->Datagram.fromTun(icmp,icmp.length,personal)).reason);
        assertEquals("protocol",assertThrows(Datagram.Stop.class,()->Datagram.fromTun(other,other.length,new TrialLimits(0))).reason);
    }

    @Test public void unrelatedProtocolsAndWidelySpacedPacketsDoNotTriggerFallback() throws Exception {
        TrialLimits policy=new TrialLimits(0,true);
        policy.otherProtocol(253,0);
        policy.otherProtocol(253,4000);
        policy.otherProtocol(253,5001); // First to third span exceeds the five-second window.
        policy.otherProtocol(254,6000);
        policy.otherProtocol(254,8000);
        assertEquals("protocol",assertThrows(Datagram.Stop.class,
            ()->policy.otherProtocol(254,11000)).reason); // Inclusive five-second boundary.
    }

    static byte[] ascii(String s) {return s.getBytes(StandardCharsets.US_ASCII);}

    private static final class LocalTurn implements AutoCloseable,MediaSession.DatagramBinder,MediaSession.Sink {
        final InetAddress loop=InetAddress.getByAddress(new byte[]{127,0,0,1});
        final DatagramSocket socket=new DatagramSocket(new InetSocketAddress(loop,0));
        final byte[] key=MessageDigest.getInstance("MD5").digest(ascii("u:fixture:p"));
        final AtomicInteger allocations=new AtomicInteger(),permissions=new AtomicInteger(),
            renewals=new AtomicInteger(), releases=new AtomicInteger();
        final BlockingQueue<byte[]> data=new LinkedBlockingQueue<>();
        final AtomicReference<Throwable> error=new AtomicReference<>();
        final BlockingQueue<String> stops=new LinkedBlockingQueue<>();
        volatile boolean denyRefresh;
        LocalTurn() throws Exception {
            Thread worker=new Thread(this::run,"test-loopback-turn");
            worker.setDaemon(true);worker.start();
        }
        public InetAddress[] resolve(String host) {return new InetAddress[]{loop};}
        public void bind(DatagramSocket client) throws java.io.IOException {
            assertTrue(client.isBound());
        }
        public void frame(byte[] body){data.add(body);}
        public void failure(String reason){stops.offer(reason);}
        void run() {
            while(!socket.isClosed()) {
                try {
                    byte[] buf=new byte[4096];
                    DatagramPacket incoming=new DatagramPacket(buf,buf.length);
                    socket.receive(incoming);
                    Stun.Frame in=new Stun.Frame(Arrays.copyOf(buf,incoming.getLength()));
                    byte[] body=reply(in);
                    socket.send(new DatagramPacket(body,body.length,incoming.getSocketAddress()));
                } catch(Throwable e) {
                    if(!socket.isClosed()) error.set(e);
                    return;
                }
            }
        }
        byte[] reply(Stun.Frame in) throws Exception {
            boolean challenge=in.type==3 && in.attr(6)==null;
            boolean indication=in.type==0x16;
            boolean erase=in.type==4 && in.attr(0xd)!=null && Stun.integer(in.required(0xd),0)==0;
            boolean deny=in.type==4 && !erase && denyRefresh;
            Stun.Builder out=new Stun.Builder(challenge ? 0x113 : indication ? 0x17 :
                deny ? 0x114 : (in.type | 0x100));
            System.arraycopy(in.raw,8,out.id,0,12);
            if(challenge) {
                out.add(9,new byte[]{0,0,4,1}).add(0x14,ascii("fixture")).add(0x15,ascii("nonce"));
            } else if(indication) {
                out.add(0x12,in.required(0x12)).add(0x13,in.required(0x13));
            } else {
                in.verify(key,Stun.MI);
                if(in.type==3) {
                    allocations.incrementAndGet();
                    out.add(0x16,Stun.xorAddress(loop.getAddress(),42000)).add(0xd,Stun.u32(120));
                } else if(in.type==8) {
                    assertTrue(Stun.word(in.required(0x12),2)!=(Stun.COOKIE>>>16));
                    permissions.incrementAndGet();
                } else if(in.type==4) {
                    if(erase) releases.incrementAndGet(); else renewals.incrementAndGet();
                    if(deny) out.add(9,new byte[]{0,0,4,86});
                    else out.add(0xd,Stun.u32(erase ? 0 : 120));
                } else {
                    throw new AssertionError(in.type);
                }
            }
            return Stun.fingerprint(challenge || indication ? out.bytes() : out.sign(key,Stun.MI));
        }
        MediaSession session(AtomicLong clock) throws Exception {return session(clock,3600);}
        MediaSession session(AtomicLong clock,int ttl) throws Exception {
            return session(profile("relay.example.org","rstream",System.currentTimeMillis()/1000+ttl),clock,false);
        }
        CallTrialProfile profile(String host,String provider,long expiresAt) throws Exception {
            // This binder routes every name to this fixture's IPv4 loopback socket.
            String grant="{\"urls\":\"turn:"+host+":"+socket.getLocalPort()
                +"?transport=udp\",\"username\":\"u\",\"credential\":\"p\""
                +(expiresAt==0 ? "" : ",\"expiresAt\":"+expiresAt)+"}";
            CallTrialProfile profile=CallTrialProfile.parse(ascii(grant));
            return profile.identified("fixture-profile","Fixture",provider,0,"");
        }
        MediaSession session(CallTrialProfile grant, AtomicLong clock,boolean trial) {
            assertTrue(CallSessions.matchesGrant("fixture-profile",grant.profileId,trial));
            return new MediaSession(grant,this,this,MediaSession::telegram,()->false,!trial,clock::get);
        }
        void exchange(MediaSession session) throws Exception {
            session.send(TrialTest.up());
            assertArrayEquals(TrialTest.down(),data.poll(2,TimeUnit.SECONDS));
        }
        public void close() {
            socket.close();
            if(error.get()!=null) throw new AssertionError("local TURN fixture",error.get());
        }
    }

    @Test(timeout=9000) public void authenticatedRenewalPermissionAndIdleReleaseAcrossMultipleLifetimes() throws Exception {
        AtomicLong clock=new AtomicLong(1000);
        try(LocalTurn turn=new LocalTurn()) {
            MediaSession s=turn.session(clock);
            try {
                s.start();
                for(int i=0;i<5;i++){
                    clock.set(1000+61000L*i);
                    turn.exchange(s);
                    s.maintain(clock.get());
                }
                assertEquals(1,turn.allocations.get());assertEquals(4,turn.renewals.get());
                assertEquals(2,turn.permissions.get());
                clock.addAndGet(TrialLimits.FLOW_IDLE_MS+1);
                s.maintain(clock.get());
                assertEquals(1,turn.releases.get());
                turn.exchange(s);
                assertEquals(2,turn.allocations.get());
            } finally {s.close();}
            assertTrue(s.releaseConfirmed());
            assertEquals(2,turn.releases.get());
        }
    }

    @Test(timeout=6000) public void signedRefreshRefusalIsReportedWithoutAllocatingAgain() throws Exception {
        AtomicLong clock=new AtomicLong(1000);
        try(LocalTurn turn=new LocalTurn()) {
            MediaSession s=turn.session(clock);
            try {
                s.start();turn.exchange(s);
                turn.denyRefresh=true;clock.addAndGet(61000);
                Exception failure=assertThrows(Stun.ServerError.class,()->s.maintain(clock.get()));
                assertEquals("signed_turn_486",MediaSession.code(failure));
                assertEquals(1,turn.allocations.get());
            } finally {s.close();}
            assertTrue(s.releaseConfirmed());
        }
    }

    @Test(timeout=150000) public void ordinaryImportExceedsBothTrialLimits() throws Exception {
        AtomicLong clock=new AtomicLong(1000);
        try(LocalTurn turn=new LocalTurn()) {
            CallTrialProfile imported=turn.profile("relay.example.org","generic",0);
            assertFalse(imported.isManagedProjectGrant());
            assertEquals(0,imported.expiresAt);
            MediaSession s=turn.session(imported,clock,false);
            byte[] up=Arrays.copyOf(TrialTest.up(),1412),down=Arrays.copyOf(TrialTest.down(),1412);
            try {
                s.start();
                boolean realtime=Boolean.getBoolean("tgws.test.realtime");
                long started=System.nanoTime();
                for(int i=0;i<1150;i++) {
                    long targetMs=i*100L;
                    if(realtime) {
                        long delay=TimeUnit.MILLISECONDS.toNanos(targetMs)-(System.nanoTime()-started);
                        if(delay>0) TimeUnit.NANOSECONDS.sleep(delay);
                    }
                    clock.set(1000+(realtime ? TimeUnit.NANOSECONDS.toMillis(System.nanoTime()-started) : targetMs));
                    s.send(up);
                    assertArrayEquals(down,turn.data.poll(2,TimeUnit.SECONDS));
                }
                assertTrue(clock.get()-1000>TrialLimits.DURATION_MS);
                assertTrue(s.summary(),s.summary().contains("up=1610000 down=1610000"));
                assertTrue(turn.stops.isEmpty());
            } finally {s.close();}
            assertTrue(s.releaseConfirmed());
        }
    }

    @Test(timeout=7000) public void evenSilentPersonalSessionStopsAtActualCredentialExpiry() throws Exception {
        AtomicLong clock=new AtomicLong(1000);
        try(LocalTurn turn=new LocalTurn()) {
            MediaSession s=turn.session(clock,3);
            try {
                s.start();
                assertEquals("expired",turn.stops.poll(4,TimeUnit.SECONDS));
                assertFalse(s.forwarding());
                assertEquals("expired",MediaSession.code(assertThrows(Exception.class,()->s.send(TrialTest.up()))));
                assertEquals(1,turn.allocations.get());
            } finally {s.close();}
            assertTrue(s.releaseConfirmed());
        }
    }
    @Test(timeout=15000) public void explicitTrialOfSameImportEnforcesBudgetAndDeadlineAndReleases() throws Exception {
        AtomicLong clock=new AtomicLong(1000);
        try(LocalTurn turn=new LocalTurn()) {
            MediaSession s=turn.session(turn.profile("relay.example.org","generic",0),clock,true);
            try {
                s.start();
                byte[] up=Arrays.copyOf(TrialTest.up(),1412);
                for(int i=0;i<1123;i++) {
                    s.send(up);
                    assertNotNull(turn.data.poll(2,TimeUnit.SECONDS));
                }
                Exception limit=assertThrows(Exception.class,()->s.send(up));
                assertEquals("byte_budget",MediaSession.code(limit));
            } finally {s.close();}
            assertTrue(s.releaseConfirmed());
            MediaSession next=turn.session(turn.profile("relay.example.org","generic",0),clock,true);
            try {
                next.start();
                turn.exchange(next);
                clock.addAndGet(TrialLimits.DURATION_MS);
                assertEquals("time",MediaSession.code(assertThrows(Exception.class,()->next.send(TrialTest.up()))));
            } finally {next.close();}
            assertTrue(next.releaseConfirmed());
            assertEquals(2,turn.releases.get());
        }
    }

    @Test(timeout=10000) public void xirsysLeaseCanContinueAfterExpiryWithoutNewIdentityOrAllocations() throws Exception {
        AtomicLong clock=new AtomicLong(1000);
        try(LocalTurn turn=new LocalTurn()) {
            long expires=System.currentTimeMillis()/1000+3;
            CallTrialProfile p=turn.profile("fixture.xirsys.com","xirsys",expires);
            assertTrue(p.supportsExistingAllocationAfterExpiry());
            MediaSession s=turn.session(p,clock,false);
            try {
                s.start();turn.exchange(s);
                TimeUnit.MILLISECONDS.sleep(Math.max(1,expires*1000-System.currentTimeMillis()+30));
                for(int i=0;i<4;i++) {
                    clock.addAndGet(61000);turn.exchange(s);s.maintain(clock.get());
                }
                byte[] newSource=TrialTest.up();
                Datagram.put(newSource,4,51000);
                s.send(newSource);
                turn.exchange(s);
                assertTrue(s.summary().contains("expired_source_packets=1"));
                assertEquals(1,turn.allocations.get());
                assertEquals(4,turn.renewals.get());
                assertEquals(2,turn.permissions.get());
                assertTrue(turn.stops.isEmpty());
                clock.addAndGet(TrialLimits.FLOW_IDLE_MS+1);
                assertEquals("expired",MediaSession.code(assertThrows(Exception.class,()->s.maintain(clock.get()))));
            } finally {s.close();}
            assertEquals(1,turn.releases.get());
        }
    }

    @Test public void delayedStopFinishOrCredentialCannotAffectReplacementSession() {
        CallSessions<String> calls=new CallSessions<>();
        long a=calls.issue();calls.attach(a,"profile-a","route-a");
        assertThrows(IllegalStateException.class,()->calls.attach(calls.issue(),"profile-b","route-b"));
        assertTrue(calls.finish(a));assertEquals("profile-a",calls.lastProfileId());
        long b=calls.issue();calls.attach(b,"profile-b","route-b");
        assertNotEquals(a,b);
        assertFalse(CallSessions.matchesGrant("profile-b","profile-a",false));
        assertNull(calls.find(a));assertFalse(calls.finish(a));
        assertEquals("route-b",calls.find(b));assertEquals("profile-b",calls.profileId());
        assertEquals(a,calls.lastId());
        assertTrue(calls.finish(b));assertNull(calls.current());
        assertEquals("profile-b",calls.lastProfileId());
        assertFalse(CallSessions.matchesGrant("","",false));
        assertTrue(CallSessions.matchesGrant("","",true));
    }
}
