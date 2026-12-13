package dev.wendercurent.tgws.turndiag;

import android.net.Network;
import android.net.VpnService;
import java.io.IOException;
import java.net.*;
import java.util.concurrent.*;
import java.util.function.BooleanSupplier;

@androidx.annotation.RequiresApi(26)
final class MediaTurnRelay {
    static CallRouteService.Relay open(CallTrialProfile profile, Network underlying, VpnService vpn,
        CallRouteService.Receiver receiver, BooleanSupplier cancelled, boolean personal) throws Exception {
        MediaSession session=create(profile,underlying,vpn,receiver,cancelled,personal);
        try { session.start(); } catch(Exception failure) {session.close();throw failure;}
        return new CallRouteService.Relay() {
            public void send(byte[] body) throws Exception {session.send(body);}
            public void close() {session.close();}
            public String summary() {return session.summary();}
        };
    }

    static void check(CallTrialProfile profile, Network underlying) throws Exception {
        long deadline=System.nanoTime()+TimeUnit.SECONDS.toNanos(16);
        MediaSession session=create(profile,underlying,null,null,()->System.nanoTime()>=deadline,false);
        try {session.start();} finally {session.close();}
        if(!session.releaseConfirmed()) throw new MediaSession.Limit("release_unconfirmed");
    }

    private static MediaSession create(CallTrialProfile profile,Network underlying,VpnService vpn,
        CallRouteService.Receiver receiver,BooleanSupplier cancelled,boolean personal) {
        MediaSession.DatagramBinder binder = new MediaSession.DatagramBinder() {
            private InetAddress[] cached;
            public void bind(DatagramSocket socket) throws IOException {
                if (cancelled.getAsBoolean())
                    throw new IOException("stopped");
                if (vpn != null && !vpn.protect(socket))
                    throw new IOException("protect failed");
                underlying.bindSocket(socket);
            }
            public InetAddress[] resolve(String host) throws IOException {
                if (cached != null)
                    return cached.clone();
                FutureTask<InetAddress[]> query = new FutureTask<>(() -> underlying.getAllByName(host));
                Thread t = new Thread(query, "call-trial-dns");
                t.setDaemon(true);
                t.start();
                try {
                    for (int i = 0; i < 40 && !cancelled.getAsBoolean(); i++) {
                        try {
                            InetAddress[] addresses=query.get(100,TimeUnit.MILLISECONDS);
                            java.util.ArrayList<InetAddress> usable=new java.util.ArrayList<>();
                            for(InetAddress addr:addresses) if(CallTrialProfile.publicRelayAddress(addr)) usable.add(addr);
                            if (usable.isEmpty()) throw new UnknownHostException();
                            cached=usable.toArray(new InetAddress[0]);
                            return cached.clone();
                        } catch (TimeoutException pending) {
                        }
                    }
                    throw new SocketTimeoutException();
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    throw new IOException("stopped");
                } catch (ExecutionException e) {
                    throw new UnknownHostException();
                } finally {
                    query.cancel(true);
                }
            }
        };
        MediaSession.Sink sink = new MediaSession.Sink() {
            public void frame(byte[] body) throws Exception {
                if (receiver != null) receiver.onFrame(body);
            }
            public void failure(String reason) {
                if (receiver != null) receiver.onFailure(reason);
            }
        };
        return new MediaSession(profile,binder,sink,MediaSession::telegram,cancelled,personal);
    }
    private MediaTurnRelay() {}
}
