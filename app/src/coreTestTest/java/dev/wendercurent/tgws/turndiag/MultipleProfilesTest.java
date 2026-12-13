package dev.wendercurent.tgws.turndiag;

import static org.junit.Assert.*;

import java.nio.charset.StandardCharsets;
import java.util.concurrent.*;
import java.util.concurrent.atomic.*;
import org.json.*;
import org.junit.Test;

public class MultipleProfilesTest {
    final PersonalProfilesTest.Memory disk = new PersonalProfilesTest.Memory();
    final PersonalProfilesTest.Time clock = new PersonalProfilesTest.Time();
    final AtomicInteger issues = new AtomicInteger();
    final PersonalProfiles.Issuer api =
        (p, id, t) -> PersonalProfilesTest.grant("issued-" + issues.incrementAndGet(), 900);
    PersonalProfiles store() {
        return new PersonalProfiles(disk, api, clock, new PersonalProfiles.State());
    }
    byte[] bytes(JSONObject doc) {
        return doc.toString().getBytes(StandardCharsets.UTF_8);
    }
    JSONObject ice(String host) throws Exception {
        return new JSONObject()
            .put("username", "opaque")
            .put("credential", "synthetic-only")
            .put("urls",
                new JSONArray()
                    .put("turn:" + host + ":80?transport=udp")
                    .put("turn:" + host + ":3478?transport=tcp")
                    .put("turns:" + host + ":443?transport=tcp"));
    }
    @Test
    public void migratesExistingIdentifierAndTokenWithoutIssuingUntilLaunch() throws Exception {
        disk.write(bytes(new JSONObject()
                             .put("version", 1)
                             .put("id", "existing-id")
                             .put("kind", "rstream")
                             .put("project", "project-old")
                             .put("token", "original-token")
                             .put("byId", true)
                             .put("host", "old.c.rstream.io")
                             .put("expiresAt", 1000)));
        PersonalProfiles s = new PersonalProfiles(disk, (p, byId, t) -> {
            assertEquals("original-token", t);
            assertTrue(byId);
            assertEquals("project-old", p);
            issues.incrementAndGet();
            return PersonalProfilesTest.grant("managed", 360);
        }, clock, new PersonalProfiles.State());
        assertEquals("existing-id", s.info().id);
        assertTrue(s.info().selected);
        assertEquals(0, issues.get());
        assertEquals(2, new JSONObject(new String(disk.read(), StandardCharsets.UTF_8)).getInt("version"));
        CallTrialProfile p = s.prepare("existing-id", false);
        assertEquals("existing-id", p.profileId);
        assertTrue(p.isManagedProjectGrant());
        assertEquals(1, issues.get());
    }
    @Test
    public void interruptedMigrationKeepsOriginalBytesForRetry() throws Exception {
        byte[] v1 = bytes(new JSONObject()
                              .put("version", 1)
                              .put("id", "kept")
                              .put("kind", "import")
                              .put("raw", ice("turn.team.example").put("v", "custom-metadata")));
        AtomicBoolean fail = new AtomicBoolean(true);
        PersonalProfilesTest.Memory source = new PersonalProfilesTest.Memory() {
            public void write(byte[] raw) {
                if (fail.getAndSet(false))
                    throw new IllegalStateException("before replacement");
                super.write(raw);
            }
        };
        source.value = v1.clone();
        PersonalProfiles s = new PersonalProfiles(source, api, clock, new PersonalProfiles.State());
        assertEquals("store_unavailable", PersonalProfiles.errorCode(assertThrows(Exception.class, s::list)));
        assertArrayEquals(v1, source.read());
        assertEquals("kept", s.info().id);
        assertEquals("turn.team.example", s.prepare(false).host);
    }
    @Test
    public void migratesImportAsUnknownManualWithoutRestartingTtl() throws Exception {
        for (long expiry : new long[] {0, 4102444800L, 1000}) {
            JSONObject raw = ice("legacy.example").put("ttl", 3600);
            disk.write(bytes(new JSONObject()
                                 .put("version", 1)
                                 .put("id", "old-import")
                                 .put("kind", "import")
                                 .put("raw", raw)
                                 .put("expiresAt", expiry)
                                 .put("host", "legacy.example")));
            PersonalProfiles s = store();
            PersonalProfiles.Info info = s.info();
            assertEquals("import", info.kind);
            assertEquals("unknown", info.origin);
            assertEquals(expiry, info.expiresAt);
            if (expiry != 1000) {
                CallTrialProfile p = s.prepare(false);
                assertFalse(p.isManagedProjectGrant());
                assertEquals(expiry, p.expiresAt);
            } else
                assertEquals("expired",
                    PersonalProfiles.errorCode(assertThrows(Exception.class, () -> s.prepare(false))));
        }
    }
    @Test
    public void stableIdsSeparateSelectionActiveGrantAndDataAcrossReopen() throws Exception {
        PersonalProfiles s = store();
        String a = s.addImport("Desk", "cloudflare", bytes(ice("turn.cloudflare.com")));
        CallTrialProfile live = s.prepare(a, false);
        String b = s.addExpress("Home", "relay.team.example:443", "login", "password");
        assertNotEquals(a, b);
        assertEquals(b, s.info().id);
        assertEquals(a, live.profileId);
        s.rename(a, "Updated");
        s.select(a);
        s = store();
        assertEquals("Updated", s.info().name);
        assertEquals(a, s.info().id);
        assertEquals(2, s.list().size());
        s.updateExpress(b, "turn:replacement.team.example:3478?transport=udp", "newlogin", "newPassword");
        assertEquals(a, s.info().id);
        assertEquals(b, s.get(b).id);
        assertEquals("newlogin", s.prepare(b, false).credential().user);
        s.delete(a);
        assertEquals(b, s.info().id);
        assertNotNull(disk.read());
        assertEquals(1, s.list().size());
        s.delete(b);
        assertNull(disk.read());
        assertEquals("none", s.info().kind);
    }
    @Test
    public void xirsysEnvelopeAndDomainAreValidatedSeparatelyFromTheLabel() throws Exception {
        JSONObject wrapped = new JSONObject().put("s", "ok").put(
            "v", new JSONObject().put("iceServers", new JSONArray().put(ice("us-turn1.xirsys.com"))));
        PersonalProfiles s = store();
        String id = s.addImport("Calls", "xirsys", bytes(wrapped));
        PersonalProfiles.Info i = s.info();
        assertTrue(i.hasUdp);
        assertTrue(i.hasTcp);
        assertTrue(i.hasTls);
        assertTrue(s.prepare(id, false).supportsExistingAllocationAfterExpiry());
        assertFalse(CallTrialProfile.parse(bytes(wrapped)).supportsExistingAllocationAfterExpiry());
        s.updateImport(id, bytes(ice("xirsys.com.unrelated.example")));
        assertFalse(s.prepare(id, false).supportsExistingAllocationAfterExpiry());
        assertThrows(Exception.class, () -> s.updateImport(id, bytes(wrapped.put("s", "error"))));
        assertEquals("xirsys.com.unrelated.example", s.get(id).host);
    }
    @Test
    public void savingTlsOnlyPreservesAdvertisedCapabilityButCannotOpenUdp() throws Exception {
        PersonalProfiles s = store();
        String id =
            s.addImport("TLS", "generic", bytes(ice("team.example").put("urls", "turns:team.example:443")));
        assertFalse(s.info().hasUdp);
        assertTrue(s.info().hasTls);
        assertEquals("tls_only",
            PersonalProfiles.errorCode(assertThrows(Exception.class, () -> s.prepare(id, false))));
    }
    @Test
    public void reimportOfSameCredentialCannotEraseOrExtendKnownDeadline() throws Exception {
        PersonalProfiles s = store();
        JSONObject raw = ice("team.example").put("expiresAt", 4102444000L);
        String id = s.addImport("Work", "generic", bytes(raw));
        raw.remove("expiresAt");
        raw.put("ttl", 3600);
        s.updateImport(id, bytes(raw));
        assertEquals(4102444000L, s.info().expiresAt);
        assertEquals(4102444000L, s.prepare(id, false).expiresAt);
        raw.put("expiresAt", 4102449000L);
        s.updateImport(id, bytes(raw));
        assertEquals(4102444000L, s.info().expiresAt);
        raw.put("credential", "fresh-grant");
        s.updateImport(id, bytes(raw));
        assertEquals(4102449000L, s.info().expiresAt);
    }
    @Test
    public void lateRefreshCannotChangeSelectionOrOverwriteRemovedProfile() throws Exception {
        CountDownLatch sent = new CountDownLatch(1), done = new CountDownLatch(1);
        AtomicInteger n = new AtomicInteger();
        PersonalProfiles s = new PersonalProfiles(disk, (p, id, t) -> {
            if (n.getAndIncrement() > 0) {
                sent.countDown();
                assertTrue(done.await(3, TimeUnit.SECONDS));
            }
            return PersonalProfilesTest.grant("managed", 180);
        }, clock, new PersonalProfiles.State());
        String a = s.addRstream("Project", "one", "token", false);
        String b = s.addImport("Backup", "generic", bytes(ice("team.example")));
        s.select(a);
        ExecutorService worker = Executors.newSingleThreadExecutor();
        try {
            Future<?> f = worker.submit(() -> s.prepare(a, true));
            assertTrue(sent.await(2, TimeUnit.SECONDS));
            s.select(b);
            s.delete(a);
            assertEquals(b, s.prepare(b, false).profileId);
            done.countDown();
            ExecutionException e = assertThrows(ExecutionException.class, () -> f.get(3, TimeUnit.SECONDS));
            assertEquals("profile_changed", PersonalProfiles.errorCode((Exception) e.getCause()));
            assertEquals(b, s.info().id);
            assertEquals(1, s.list().size());
            assertEquals(b, s.prepare(b, false).profileId);
        } finally {
            done.countDown();
            worker.shutdownNow();
        }
    }
}
