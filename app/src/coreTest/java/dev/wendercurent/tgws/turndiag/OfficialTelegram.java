package dev.wendercurent.tgws.turndiag;

import android.content.Context;
import android.content.pm.PackageManager;

/** The VPN admits one installed official client; prefer the Play package when both exist. */
public final class OfficialTelegram {
    public static String installed(Context context) {
        for (String id : new String[] {"org.telegram.messenger", "org.telegram.messenger.web"}) {
            try {
                if (context.getPackageManager().getApplicationInfo(id, 0).enabled) return id;
            } catch (PackageManager.NameNotFoundException ignored) {
                // Check the standalone distribution next.
            }
        }
        return null;
    }

    private OfficialTelegram() {}
}
