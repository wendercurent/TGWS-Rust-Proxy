package dev.wendercurent.tgws.turndiag;

import static org.junit.Assert.*;

import java.nio.charset.StandardCharsets;
import java.util.concurrent.*;
import java.util.concurrent.atomic.*;
import org.json.*;
import org.junit.Test;

public class PersonalProfilesTest {
    static byte[] grant(String user, int ttl) throws Exception {
        return new JSONObject()
            .put("username", user)
            .put("credential", "ephemeral-only")
            .put("urls", new JSONArray().put("turn:eu-west-2.c.rstream.io:3478?transport=udp"))
            .put("ttl", ttl)
            .toString()
            .getBytes(StandardCharsets.UTF_8);
    }
    static class Memory implements PersonalProfiles.Storage {
        byte[] value;
        public byte[] read() {
            return value == null ? null : value.clone();
        }
        public void write(byte[] raw) {
            value = raw.clone();
        }
        public void delete() {
            value = null;
        }
    }
    static class Time implements PersonalProfiles.Clock {
        long wall = System.currentTimeMillis() / 1000, elapsed = 100;
        public long wall() {
            return wall;
        }
        public long elapsed() {
            return elapsed;
        }
    }
    @Test
    public void importedProfileSurvivesProcessRestartAndBadReplacement() throws Exception {
        Memory disk = new Memory();
        Time time = new Time();
        PersonalProfiles.Issuer never = (p, b, t) -> {
            throw new AssertionError("import contacted API");
        };
        PersonalProfiles first = new PersonalProfiles(disk, never, time, new PersonalProfiles.State());
        assertEquals("none", first.info().kind);
        first.saveImport(grant("opaque", 30));
        assertThrows(Exception.class, () -> first.saveImport("invalid".getBytes(StandardCharsets.UTF_8)));
        PersonalProfiles afterRestart = new PersonalProfiles(disk, never, time, new PersonalProfiles.State());
        assertEquals("import", afterRestart.info().kind);
        assertFalse(afterRestart.prepare(false).isManagedProjectGrant());
        assertEquals(0, afterRestart.prepare(false).expiresAt);
        assertEquals("opaque", afterRestart.prepare(true).credential().user);
        afterRestart.delete();
        assertEquals("none", afterRestart.info().kind);
        assertEquals("no_profile",
            PersonalProfiles.errorCode(assertThrows(Exception.class, () -> afterRestart.prepare(false))));
    }
    @Test
    public void leaseUsesReceivedTtlAndMonotonicTimeAndNeverPersistsTemporaryCredentials() throws Exception {
        Memory disk = new Memory();
        Time time = new Time();
        AtomicInteger calls = new AtomicInteger();
        PersonalProfiles.Issuer api = (p, id, t) -> grant("opaque" + calls.incrementAndGet(), 180);
        PersonalProfiles s = new PersonalProfiles(disk, api, time, new PersonalProfiles.State());
        s.saveRstream("my-project", "test-token");
        long first = time.wall;
        assertEquals(first + 180, s.info().expiresAt);
        assertTrue(s.prepare(false).isManagedProjectGrant());
        assertEquals("opaque1", s.prepare(false).credential().user);
        assertFalse(new String(disk.value, StandardCharsets.UTF_8).contains("ephemeral-only"));
        time.wall -= 5;
        time.elapsed += 125;
        assertEquals("opaque2", s.prepare(false).credential().user);
        assertEquals("opaque3", s.prepare(true).credential().user);
        PersonalProfiles restarted = new PersonalProfiles(disk, api, time, new PersonalProfiles.State());
        assertEquals("opaque4", restarted.prepare(false).credential().user);
    }
    @Test
    public void deniedReplacementAndRateLimitingPreservePriorConfiguration() throws Exception {
        Memory disk = new Memory();
        Time time = new Time();
        AtomicInteger count = new AtomicInteger();
        PersonalProfiles.Issuer api = (p, id, t) -> {
            count.incrementAndGet();
            if (t.equals("bad"))
                throw new RstreamIssuer.Failure("api_401", 0);
            if (t.equals("rate"))
                throw new RstreamIssuer.Failure("api_429", 10);
            return grant("owner", 180);
        };
        PersonalProfiles s = new PersonalProfiles(disk, api, time, new PersonalProfiles.State());
        s.saveRstream("project", "original");
        assertThrows(Exception.class, () -> s.saveRstream("another", "bad"));
        assertEquals("owner", s.prepare(false).credential().user);
        assertThrows(Exception.class, () -> s.saveRstream("another", "rate"));
        assertThrows(Exception.class, () -> s.saveRstream("another", "rate"));
        assertEquals(3, count.get());
        time.elapsed += 11;
        assertThrows(Exception.class, () -> s.saveRstream("another", "rate"));
        assertEquals(4, count.get());
        s.delete();
        assertNull(disk.read());
        assertEquals("none", s.info().kind);
    }
    @Test
    public void logoutDuringIssuanceCannotResurrectProfile() throws Exception {
        Memory disk = new Memory();
        Time time = new Time();
        CountDownLatch request = new CountDownLatch(1), resume = new CountDownLatch(1);
        PersonalProfiles s = new PersonalProfiles(disk, (p, id, t) -> {
            request.countDown();
            assertTrue(resume.await(3, TimeUnit.SECONDS));
            return grant("owner", 180);
        }, time, new PersonalProfiles.State());
        s.saveImport(grant("previous", 180));
        ExecutorService worker = Executors.newSingleThreadExecutor();
        try {
            Future<?> save = worker.submit(() -> {
                s.saveRstream("project", "only-this-token");
                return null;
            });
            assertTrue(request.await(2, TimeUnit.SECONDS));
            s.delete();
            resume.countDown();
            ExecutionException failure =
                assertThrows(ExecutionException.class, () -> save.get(3, TimeUnit.SECONDS));
            assertEquals("profile_changed", PersonalProfiles.errorCode((Exception) failure.getCause()));
            assertNull(disk.read());
            assertEquals("none", s.info().kind);
        } finally {
            resume.countDown();
            worker.shutdownNow();
        }
    }
}
