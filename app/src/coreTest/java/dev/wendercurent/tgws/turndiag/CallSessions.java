package dev.wendercurent.tgws.turndiag;

import java.security.SecureRandom;

/** All operations take place under the service's single admission lock (this instance). */
final class CallSessions<T> {
    private long sequence = new SecureRandom().nextLong() & Long.MAX_VALUE;
    private long id, lastId;
    private String profileId = "", lastProfileId = "";
    private T current;

    long issue() {
        sequence = sequence == Long.MAX_VALUE ? 1 : sequence + 1;
        return sequence;
    }
    static boolean matchesGrant(String requested, String actual, boolean trial) {
        return requested != null && requested.equals(actual) && (trial || !requested.isEmpty());
    }
    void attach(long ticket, String profile, T value) {
        if (current != null || ticket == 0 || value == null) throw new IllegalStateException();
        id = ticket;
        profileId = profile;
        current = value;
    }
    T current() { return current; }
    T find(long ticket) { return ticket > 0 && id == ticket ? current : null; }
    long id() { return id; }
    String profileId() { return profileId; }
    long lastId() { return lastId; }
    String lastProfileId() { return lastProfileId; }

    boolean finish(long ticket) {
        if (find(ticket) == null) return false;
        current = null;
        failedOrFinished(id, profileId);
        id = 0;
        profileId = "";
        return true;
    }
    void failedOrFinished(long ticket, String profile) {
        if (current != null) throw new IllegalStateException();
        lastId = ticket;
        lastProfileId = profile == null ? "" : profile;
    }
}
