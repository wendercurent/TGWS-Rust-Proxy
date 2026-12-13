package dev.wendercurent.tgws.turndiag;

import static com.amurcanov.tgwsproxy.ui.CallsProfilesKt.primaryProfileAction;
import static com.amurcanov.tgwsproxy.ui.CallsProfilesKt.needsProfileUpdate;
import static com.amurcanov.tgwsproxy.ui.CallsProfilesKt.switchAction;
import static com.amurcanov.tgwsproxy.ui.PersonalCallsActivityKt.routeMessage;
import static org.junit.Assert.*;

import com.amurcanov.tgwsproxy.ui.ProfileAction;
import com.amurcanov.tgwsproxy.ui.RouteUi;
import org.junit.Test;

public class ProfileActionsTest {
    @Test
    public void savedProfileCanStartWithoutProbeAndAddingAnotherCannotSwitchTheLiveCall() throws Exception {
        MultipleProfilesTest fixture = new MultipleProfilesTest();
        PersonalProfiles store = fixture.store();
        String first = store.addImport("Desk", "generic", fixture.bytes(fixture.ice("desk.example")));
        assertEquals(0L, store.info().expiresAt);
        assertEquals(ProfileAction.Enable, primaryProfileAction(store.info(), new RouteUi()));
        RouteUi live = new RouteUi("active", true, true, false, "", 10, 500, 300, 11, first);
        String second = store.addExpress("Home", "home.example:3478", "name", "fixture");
        assertEquals(second, store.info().id);
        assertNull(primaryProfileAction(store.info(), live));
        assertEquals(ProfileAction.Select, primaryProfileAction(store.get(first), live));
        assertEquals(first, live.getOwner());
        assertEquals(ProfileAction.Enable, primaryProfileAction(store.get(second), new RouteUi()));
        assertEquals(0, fixture.issues.get());
    }

    @Test
    public void switchRechecksExpiryAtConfirmationButManagedOrUndatedProfilesRemainEligible() throws Exception {
        MultipleProfilesTest fixture = new MultipleProfilesTest();
        PersonalProfiles store = fixture.store();
        String old = store.addExpress("Live", "live.example:3478", "name", "fixture");
        fixture.clock.wall -= 300;
        long deadline = fixture.clock.wall + 120;
        String target = store.addImport("Desk", "generic",
            fixture.bytes(fixture.ice("desk.example").put("expiresAt", deadline)));
        RouteUi live = new RouteUi("active", true, true, false, "", 10, 500, 300, 11, old);
        assertEquals(ProfileAction.Switch, switchAction(store.get(target), live, 11, deadline - 1));
        assertNull(switchAction(store.get(target), live, 10, deadline - 1));
        fixture.clock.wall = deadline;
        assertTrue(needsProfileUpdate(store.get(target), fixture.clock.wall));
        assertEquals(ProfileAction.Edit, switchAction(store.get(target), live, 11, deadline));
        assertNull(switchAction(store.get(target), live, 10, deadline));
        assertEquals(ProfileAction.Edit, primaryProfileAction(store.get(target), live));
        assertEquals(ProfileAction.Edit, primaryProfileAction(store.get(target), new RouteUi()));
        assertEquals("expired", PersonalProfiles.errorCode(assertThrows(Exception.class, () -> store.prepare(target, false))));
        assertFalse(needsProfileUpdate(store.get(old), deadline));
        store.updateImport(target, fixture.bytes(fixture.ice("fresh.example").put("credential", "new-fixture")));
        assertEquals(ProfileAction.Switch, switchAction(store.get(target), live, 11, deadline));
        String project = store.addRstream("Auto", "one", "token", false);
        assertEquals(ProfileAction.Switch, switchAction(store.get(project), live, 11, store.get(project).expiresAt + 1));
        assertEquals(1, fixture.issues.get());
    }

    @Test
    public void incompatibleImportNeedsUpdateAndNetworkErrorsDoNotClaimExpiry() throws Exception {
        MultipleProfilesTest fixture = new MultipleProfilesTest();
        PersonalProfiles store = fixture.store();
        store.addImport("TLS", "generic", fixture.bytes(fixture.ice("team.example")
            .put("urls", "turns:team.example:443")));
        assertEquals(ProfileAction.Edit, primaryProfileAction(store.info(), new RouteUi()));
        assertTrue(routeMessage("expired").contains("истёк"));
        for (String code : new String[] {"no_reply", "network", "deadline", "api_network", "signed_turn_401"})
            assertFalse(routeMessage(code).contains("истёк"));
    }
}
