package dev.wendercurent.tgws.turndiag;

/** Both observers and the validation recheck run on the same Android handler. */
final class UnderlayWatch<N> {
    static final long VALIDATION_GRACE_MS = 2000;
    private final N pinned;
    private N currentDefault;
    private long deadline = -1;

    UnderlayWatch(N pinned) { this.pinned = pinned; }

    void defaultAvailable(N network) { currentDefault = network; }

    void defaultLost(N network) {
        if (network.equals(currentDefault)) currentDefault = null;
    }

    String defaultCapabilities(N network, boolean validatedPhysical) {
        return validatedPhysical && network.equals(currentDefault) && !pinned.equals(network)
            ? "network_default_switched" : null;
    }

    String physicalLost(N network) {
        return pinned.equals(network) ? "network_pin_lost" : null;
    }

    String physicalSample(boolean physical, boolean validated, long now) {
        if (!physical) return "network_pin_unusable";
        if (validated) deadline = -1;
        else {
            if (deadline < 0) deadline = now + VALIDATION_GRACE_MS;
            if (now >= deadline) return "network_pin_unvalidated";
        }
        return null;
    }

    long recheckAt() { return deadline; }
}
