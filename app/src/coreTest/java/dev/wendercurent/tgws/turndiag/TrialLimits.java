package dev.wendercurent.tgws.turndiag;

import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;

@androidx.annotation.RequiresApi(26)
final class TrialLimits {
    static final long DURATION_MS = 105_000;
    static final long NO_REPLY_MS = 20_000;
    static final int MAX_BYTES = 3 * 1024 * 1024;
    private static final int MAX_FLOWS = 64, MAX_SOURCES = 8;
    static final long FLOW_IDLE_MS = 120_000L;
    private final Map<Long, Long> flows = new HashMap<>();
    private final boolean personal;
    private final long started;
    private long unansweredSince = -1;
    private long up, down, skippedControl, rejectedTun;
    private int lastProtocol = -1, lastIcmpType = -1;
    private long icmpPortUnreachable, window=-1, lastPaired=-2, run, bestRun, allPaired;
    private boolean sentInWindow, receivedInWindow;
    private static final long OTHER_PROTOCOL_WINDOW_MS = 5000;
    private long ignoredOtherIpv4, previousOtherAt, lastOtherAt;
    private int otherCount, otherProtocol = -1;

    // Three packets of the same unsupported protocol in five seconds without
    // intervening accepted media indicate traffic that this UDP route would blackhole.
    synchronized void otherProtocol(int protocol, long now) throws Datagram.Stop {
        if (!personal) throw new Datagram.Stop("protocol");
        if (otherProtocol != protocol) otherCount = 0;
        otherProtocol = protocol;
        if (otherCount >= 2 && now - previousOtherAt <= OTHER_PROTOCOL_WINDOW_MS) {
            rejectedTun++;
            throw new Datagram.Stop("protocol");
        }
        previousOtherAt = lastOtherAt;
        lastOtherAt = now;
        otherCount = Math.min(2, otherCount + 1);
        ignoredOtherIpv4++;
    }
    synchronized long tx() {return up;}
    synchronized long rx() {return down;}
    private long firstPacket = -1, lastPacket;

    TrialLimits(long now) { this(now,false); }
    TrialLimits(long now,boolean personal) { started = now; this.personal=personal; }
    synchronized boolean knows(long tuple) { return flows.containsKey(tuple); }
    synchronized void classify(int protocol, int icmpType) {lastProtocol=protocol; lastIcmpType=icmpType;}
    synchronized void icmp() {icmpPortUnreachable++;}
    synchronized void outbound(byte[] f, long now) throws Datagram.Stop {
        checkTime(now);
        int local = Datagram.word(f, 4), peer = Datagram.address(f, 6), remote = Datagram.word(f, 10);
        long key = Datagram.flowKey(peer, local, remote);
        if (!flows.containsKey(key)) {
            if (personal) flows.values().removeIf(seen -> now - seen >= FLOW_IDLE_MS);
            Set<Integer> sources = new HashSet<>();
            for (long known : flows.keySet()) sources.add((int)(known >>> 16) & 65535);
            if (flows.size() >= MAX_FLOWS || (!sources.contains(local) && sources.size() >= MAX_SOURCES))
                throw new Datagram.Stop("flows");
        }
        checkBudget(f);
        flows.put(key, now);
        up += f.length - Datagram.TUPLE;
        mark(now, true);
        if (unansweredSince < 0) unansweredSince = now;
    }
    synchronized void inbound(byte[] f, long now) throws Datagram.Stop {
        checkTime(now);
        if (f.length <= Datagram.TUPLE || f.length > Datagram.TUPLE + Datagram.MAX_PAYLOAD
                || Datagram.address(f, 6) != Datagram.LOCAL || !Datagram.permitted(Datagram.address(f, 0))
                || !flows.containsKey(Datagram.flowKey(Datagram.address(f, 0), Datagram.word(f, 10), Datagram.word(f, 4))))
            throw new Datagram.Stop("reply");
        checkBudget(f);
        flows.put(Datagram.flowKey(Datagram.address(f,0),Datagram.word(f,10),Datagram.word(f,4)),now);
        down += f.length - Datagram.TUPLE;
        mark(now, false);
        unansweredSince = -1;
    }
    private void checkBudget(byte[] f) throws Datagram.Stop {
        if (!personal && up + down + f.length - Datagram.TUPLE > MAX_BYTES) throw new Datagram.Stop("quota");
    }
    synchronized void checkTime(long now) throws Datagram.Stop {
        if (!personal && now - started >= DURATION_MS) throw new Datagram.Stop("time");
        if (unansweredSince >= 0 && now - unansweredSince >= NO_REPLY_MS) throw new Datagram.Stop("no_reply");
    }
    private void mark(long now, boolean outgoing) {
        otherCount = 0;
        if (firstPacket < 0) firstPacket = now;
        lastPacket=Math.max(lastPacket,now);
        long current=(now-started)/5000;
        if (window!=current) {window=current;sentInWindow=false;receivedInWindow=false;}
        if (outgoing) sentInWindow=true; else receivedInWindow=true;
        if(sentInWindow && receivedInWindow && lastPaired!=current) {
            run=lastPaired+1==current ? run+1 : 1;
            lastPaired=current; bestRun=Math.max(bestRun,run); allPaired++;
        }
    }
    synchronized void skipControl() throws Datagram.Stop {
        if (!personal && skippedControl == 32) { rejectedTun++; throw new Datagram.Stop("control_limit"); }
        skippedControl++;
    }
    synchronized void rejectTun() { rejectedTun++; }
    synchronized long pairedWindows() {return allPaired;}
    synchronized long longestPairRun() {return bestRun;}
    synchronized String aggregate(long now) {
        long span = firstPacket < 0 ? 0 : (lastPacket-firstPacket)/1000;
        return "elapsed_s=" + (now-started)/1000 + " traffic_span_s=" + span
                + " accepted_up_bytes=" + up + " accepted_down_bytes=" + down
                + " skipped_control=" + Math.max(0, skippedControl - ignoredOtherIpv4) + " rejected_tun=" + rejectedTun
                + " ignored_other_ipv4=" + ignoredOtherIpv4 + " other_ip_protocol=" + otherProtocol
                + " ip_protocol=" + lastProtocol + " icmp_type=" + lastIcmpType + " icmp_port_unreachable=" + icmpPortUnreachable
                + " paired_5s=" + pairedWindows() + " max_consecutive_5s=" + longestPairRun();
    }
    synchronized String totals(long now) {
        long span = firstPacket < 0 ? 0 : (lastPacket-firstPacket)/1000;
        return (now-started)/1000 + " с с запуска · между первым и последним пакетом " + span + " с\n"
                + "От Telegram " + up + " Б · от шлюза " + down + " Б\n"
                + "Интервалы по 5 с с обменом в обе стороны " + pairedWindows()
                + " · подряд до " + longestPairRun();
    }
}
