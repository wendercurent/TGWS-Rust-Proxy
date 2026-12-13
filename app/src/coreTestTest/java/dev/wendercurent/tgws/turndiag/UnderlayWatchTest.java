package dev.wendercurent.tgws.turndiag;

import org.junit.Test;
import static org.junit.Assert.*;

public class UnderlayWatchTest {
    @Test public void vpnTakesDefaultRoleWithoutLosingPinnedWifi() {
        UnderlayWatch<String> w = new UnderlayWatch<>("wifi");
        w.defaultAvailable("wifi"); assertNull(w.defaultCapabilities("wifi", true));
        w.defaultAvailable("ownVpn"); w.defaultLost("wifi");
        assertNull(w.defaultCapabilities("ownVpn", false));
        assertNull(w.physicalSample(true, true, 0));
        assertEquals(-1, w.recheckAt());
    }
    @Test public void simultaneousCellularNetworksDoNotImplyDefaultHandover() {
        UnderlayWatch<String> w = new UnderlayWatch<>("wifi");
        w.defaultAvailable("ownVpn");
        assertNull(w.defaultCapabilities("cell1", true));
        assertNull(w.defaultCapabilities("cell2", true));
        assertNull(w.physicalLost("cell1"));
        assertNull(w.physicalLost("cell2"));
    }
    @Test public void onlyAnotherCurrentValidatedPhysicalDefaultStopsTrial() {
        UnderlayWatch<String> w = new UnderlayWatch<>("wifi");
        w.defaultAvailable("cell1"); w.defaultAvailable("ownVpn");
        assertNull(w.defaultCapabilities("cell1", true));
        w.defaultAvailable("cell2"); w.defaultLost("ownVpn");
        assertNull(w.defaultCapabilities("cell2", false));
        assertEquals("network_default_switched", w.defaultCapabilities("cell2", true));
        assertEquals("network_pin_lost", w.physicalLost("wifi"));
    }
    @Test public void persistentAndTransientValidationLossAreDifferent() {
        UnderlayWatch<String> w = new UnderlayWatch<>("wifi");
        assertNull(w.physicalSample(true,false,100)); assertEquals(2100,w.recheckAt());
        assertNull(w.physicalSample(true,false,2099)); assertEquals(2100,w.recheckAt());
        assertNull(w.physicalSample(true,true,2100)); assertEquals(-1,w.recheckAt());
        assertNull(w.physicalSample(true,false,5000));
        assertEquals("network_pin_unvalidated",w.physicalSample(true,false,7000));
        assertEquals("network_pin_unusable",w.physicalSample(false,false,100));
    }
}
