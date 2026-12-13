package dev.wendercurent.tgws.turndiag;

import com.amurcanov.tgwsproxy.R;

import android.app.Activity;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.res.AssetFileDescriptor;
import android.net.*;
import android.os.*;
import android.view.*;
import android.widget.*;
import java.io.*;
import java.util.Arrays;

/**
 * Internal Core Test screen. The content URI and provider response never enter a saved state or service
 * Intent.
 */
@androidx.annotation.RequiresApi(26)
public final class CallTrialActivity extends Activity {
    private static final int PICK = 1, CONSENT = 2;
    private static final class Selection {
        CallTrialProfile profile;
        boolean waiting;
        long ticket;
    }
    private final Handler ui = new Handler(Looper.getMainLooper());
    private Selection selection;
    private CancellationSignal reading;
    private TextView profileStatus, serviceStatus;
    private Button pick, start, stop, openTelegram;
    private final Runnable tick = new Runnable() {
        public void run() {
            refresh();
            ui.postDelayed(this, 800);
        }
    };
    public void onCreate(Bundle state) {
        super.onCreate(state);
        setTitle("Проверка звонка");
        selection = (Selection) getLastNonConfigurationInstance();
        if (selection == null)
            selection = new Selection();
        int gap = (int) (16 * getResources().getDisplayMetrics().density);
        ScrollView scroll = new ScrollView(this);
        LinearLayout form = new LinearLayout(this);
        form.setOrientation(LinearLayout.VERTICAL);
        form.setPadding(gap, gap, gap, gap);
        scroll.addView(form);
        TextView help = new TextView(this);
        help.setText(R.string.turn_trial_explainer);
        form.addView(help);
        pick = button(form, "Выбрать временный JSON", v -> pick());
        profileStatus = new TextView(this);
        form.addView(profileStatus);
        start = button(form, "Запустить проверку", v -> requestConsent());
        stop = button(form, "Остановить", v -> {
            CallRouteService.stopSession(selection.ticket);
            refresh();
        });
        openTelegram = button(form, "Открыть Telegram", v -> openTelegram());
        serviceStatus = new TextView(this);
        form.addView(serviceStatus);
        setContentView(scroll);
        if (selection.profile != null)
            describe();
        refresh();
    }
    private Button button(LinearLayout form, String label, View.OnClickListener action) {
        Button b = new Button(this);
        b.setText(label);
        b.setOnClickListener(action);
        form.addView(b);
        return b;
    }
    private void refresh() {
        boolean active = CallRouteService.active();
        if (selection.profile != null) {
            try {
                selection.profile.requireFresh();
            } catch (CallTrialProfile.Invalid expired) {
                discard();
                profileStatus.setText(message(expired));
            }
        }
        pick.setEnabled(!active && reading == null && !selection.waiting);
        start.setEnabled(selection.profile != null && !active && reading == null && !selection.waiting);
        stop.setEnabled(active && selection.ticket > 0 && selection.ticket == CallRouteService.sessionId());
        openTelegram.setEnabled(selection.ticket > 0 && selection.ticket == CallRouteService.sessionId() && CallRouteService.routed());
        String status = CallRouteService.status();
        serviceStatus.setText(status);
    }
    private void describe() {
        CallTrialProfile p = selection.profile;
        if (p == null)
            return;
        String name = CallTrialProfile.CLOUDFLARE.equals(p.host)
            ? "Cloudflare · звонок через этот сервис ещё не испытан"
            : p.host.endsWith(".rstream.io") ? "rstream · TURN/UDP" : "TURN/UDP · " + p.host;
        String deadline = p.expiresAt == 0 ? "Срок проверит TURN-сервер."
                                           : "Действует до "
                + android.text.format.DateFormat.getTimeFormat(this).format(
                    new java.util.Date(p.expiresAt * 1000))
                + ".";
        profileStatus.setText(getString(R.string.turn_profile_deadline, name, deadline));
    }
    private void pick() {
        Intent choose =
            new Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*");
        try {
            startActivityForResult(choose, PICK);
        } catch (android.content.ActivityNotFoundException e) {
            profileStatus.setText(R.string.turn_picker_unavailable);
        }
    }
    private void discard() {
        if (selection.profile != null)
            selection.profile.clear();
        selection.profile = null;
        selection.waiting = false;
    }
    private void read(Uri uri) {
        discard();
        if (uri == null || !"content".equals(uri.getScheme())) {
            profileStatus.setText(R.string.turn_picker_document);
            return;
        }
        CancellationSignal signal = new CancellationSignal();
        reading = signal;
        profileStatus.setText(R.string.turn_reading_profile);
        refresh();
        Runnable timeout = () -> {
            if (reading == signal) {
                reading = null;
                signal.cancel();
                profileStatus.setText(R.string.turn_file_timeout);
                refresh();
            }
        };
        ui.postDelayed(timeout, 10000);
        Thread worker = new Thread(() -> {
            CallTrialProfile loaded = null;
            String error = null;
            try (AssetFileDescriptor fd =
                     getContentResolver().openAssetFileDescriptor(uri, "r", signal)) {
                if (fd == null || fd.getLength() > 32768)
                    throw new CallTrialProfile.Invalid("invalid_profile");
                try (InputStream input = fd.createInputStream()) {
                    byte[] data = new byte[32769];
                    try {
                        int at = 0;
                        while (at < data.length) {
                            int n = input.read(data, at, data.length - at);
                            if (n < 0)
                                break;
                            if (n == 0 || signal.isCanceled())
                                throw new IOException();
                            at += n;
                        }
                        if (at == 0 || at > 32768)
                            throw new CallTrialProfile.Invalid("invalid_profile");
                        byte[] raw = Arrays.copyOf(data, at);
                        try {
                            loaded = CallTrialProfile.parse(raw);
                        } finally {
                            Arrays.fill(raw, (byte) 0);
                        }
                    } finally {
                        Arrays.fill(data, (byte) 0);
                    }
                }
            } catch (Exception e) {
                error = message(e);
            }
            final CallTrialProfile result = loaded;
            final String problem = error;
            ui.post(() -> {
                if (isDestroyed() || reading != signal) {
                    if (result != null)
                        result.clear();
                    return;
                }
                ui.removeCallbacks(timeout);
                reading = null;
                selection.profile = result;
                if (result != null)
                    describe();
                else
                    profileStatus.setText(problem);
                refresh();
            });
        }, "call-profile-reader");
        worker.setDaemon(true);
        worker.start();
    }
    private static String message(Exception e) {
        if (e instanceof CallTrialProfile.Invalid) {
            switch (((CallTrialProfile.Invalid) e).code) {
                case "expired":
                    return "Срок профиля истёк. Выберите новый временный JSON.";
                case "missing_udp_grant":
                    return "В профиле нужен выданный вашим сервисом адрес TURN/UDP с учётными данными.";
                case "invalid_expiry":
                    return "Не удалось прочитать время истечения профиля.";
            }
        }
        return "Не удалось прочитать профиль. Выберите временный файл провайдера с полем urls или "
               + "iceServers.";
    }
    private boolean vpnActive() {
        ConnectivityManager manager = getSystemService(ConnectivityManager.class);
        if (manager == null)
            return true;
        for (Network n : manager.getAllNetworks()) {
            NetworkCapabilities caps = manager.getNetworkCapabilities(n);
            if (caps != null && caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN))
                return true;
        }
        return false;
    }
    private void requestConsent() {
        try {
            if (selection.profile == null || CallRouteService.active())
                return;
            selection.profile.requireFresh();
            if (OfficialTelegram.installed(this) == null)
                throw new PackageManager.NameNotFoundException();
            if (vpnActive()) {
                profileStatus.setText(R.string.turn_disconnect_vpn);
                return;
            }
            Intent consent = VpnService.prepare(this);
            if (consent != null) {
                selection.waiting = true;
                refresh();
                startActivityForResult(consent, CONSENT);
            } else
                launch();
        } catch (PackageManager.NameNotFoundException e) {
            profileStatus.setText(R.string.turn_missing_telegram);
        } catch (CallTrialProfile.Invalid e) {
            discard();
            profileStatus.setText(message(e));
            refresh();
        } catch (RuntimeException e) {
            selection.waiting = false;
            profileStatus.setText(R.string.turn_vpn_denied);
            refresh();
        }
    }
    private void launch() {
        selection.waiting = false;
        if (selection.profile == null) {
            profileStatus.setText(R.string.turn_pick_again);
            refresh();
            return;
        }
        if (vpnActive()) {
            profileStatus.setText(R.string.turn_other_vpn);
            refresh();
            return;
        }
        CallTrialProfile transfer = selection.profile;
        selection.profile = null;
        selection.ticket = CallRouteService.startSession(this, transfer, OfficialTelegram.installed(this), transfer.profileId, true);
        if (selection.ticket > 0) {
            profileStatus.setText(R.string.turn_profile_sent);
        } else {
            profileStatus.setText(R.string.turn_start_failed);
        }
        refresh();
    }
    private void openTelegram() {
        String telegram = OfficialTelegram.installed(this);
        Intent launch = telegram == null ? null : getPackageManager().getLaunchIntentForPackage(telegram);
        if (launch != null)
            try {
                startActivity(launch);
                return;
            } catch (RuntimeException ignored) {
            }
        profileStatus.setText(R.string.turn_open_home);
    }
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request == PICK && result == RESULT_OK && data != null)
            read(data.getData());
        if (request == CONSENT) {
            selection.waiting = false;
            if (result == RESULT_OK)
                launch();
            else {
                profileStatus.setText(R.string.turn_vpn_permission);
                refresh();
            }
        }
    }
    protected void onStart() {
        super.onStart();
        ui.post(tick);
    }
    protected void onStop() {
        ui.removeCallbacks(tick);
        super.onStop();
    }
    public Object onRetainNonConfigurationInstance() {
        return selection;
    }
    protected void onDestroy() {
        ui.removeCallbacksAndMessages(null);
        if (reading != null) {
            reading.cancel();
            reading = null;
        }
        if (!isChangingConfigurations())
            discard();
        super.onDestroy();
    }
}
