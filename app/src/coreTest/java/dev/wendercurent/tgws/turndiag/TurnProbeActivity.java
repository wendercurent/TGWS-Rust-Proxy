package dev.wendercurent.tgws.turndiag;

import com.amurcanov.tgwsproxy.R;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.ViewGroup;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.util.Arrays;

@androidx.annotation.RequiresApi(26)
public final class TurnProbeActivity extends Activity {
    private static final String TAG = "TgwsTurnCheck";
    private final Handler main = new Handler(Looper.getMainLooper());
    private Button select;
    private TextView status;
    private TurnClient active;
    private String lastStage;
    private long runNumber;

    @Override
    public void onCreate(Bundle state) {
        super.onCreate(state);
        setTitle("Проверка TURN");
        LinearLayout layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        int pad = (int) (20 * getResources().getDisplayMetrics().density);
        layout.setPadding(pad, pad, pad, pad);
        select = new Button(this);
        select.setText(R.string.turn_choose_profile);
        select.setOnClickListener(v -> {
            Intent choose =
                new Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE);
            choose.setType("*/*");
            startActivityForResult(choose, 1);
        });
        status = new TextView(this);
        status.setText(R.string.turn_stun_request);
        layout.addView(select,
            new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        layout.addView(status);
        setContentView(layout);
    }
    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode != 1 || resultCode != RESULT_OK || data == null || data.getData() == null
            || active != null)
            return;
        final Uri uri = data.getData();
        if (!"content".equals(uri.getScheme()))
            return;
        select.setEnabled(false);
        lastStage = "profile";
        status.setText(lastStage);
        final long number = ++runNumber;
        final TurnClient client = new TurnClient(label -> main.post(() -> {
            if (number == runNumber && active != null) {
                lastStage = label;
                status.setText(label);
                Log.i(TAG, "stage=" + label);
            }
        }));
        active = client;
        main.postDelayed(() -> {
            if (active == client)
                finishRun(client, false, "deadline");
        }, 20000);
        Thread worker = new Thread(() -> {
            boolean ok = false;
            String failure = "";
            try {
                Provider profile;
                try (InputStream input = getContentResolver().openInputStream(uri)) {
                    if (input == null)
                        throw new java.io.IOException();
                    ByteArrayOutputStream dataBytes = new ByteArrayOutputStream();
                    byte[] scratch = new byte[2048];
                    for (int n; (n = input.read(scratch)) != -1;) {
                        if (n == 0 || dataBytes.size() + n > 32768)
                            throw new java.io.IOException();
                        dataBytes.write(scratch, 0, n);
                    }
                    byte[] raw = dataBytes.toByteArray();
                    try {
                        profile = Provider.parse(raw);
                    } finally {
                        Arrays.fill(raw, (byte) 0);
                        Arrays.fill(scratch, (byte) 0);
                    }
                }
                client.probe(profile);
                ok = true;
            } catch (Exception error) {
                failure = Stun.failureCode(error);
            }
            final String resultCodeLabel = failure;
            final boolean result = ok;
            main.post(() -> {
                if (active == client)
                    finishRun(client, result, resultCodeLabel);
            });
        }, "one-turn-check");
        worker.setDaemon(true);
        worker.start();
    }
    private void finishRun(TurnClient client, boolean ok, String code) {
        client.close();
        active = null;
        select.setEnabled(true);
        status.setText(ok ? getString(R.string.turn_stun_ok)
                          : getString(R.string.turn_stun_failure, lastStage, code));
        Log.i(TAG, ok ? "result=pass" : "result=fail stage=" + lastStage);
    }
    @Override
    public void onDestroy() {
        main.removeCallbacksAndMessages(null);
        if (active != null) {
            active.close();
            active = null;
        }
        super.onDestroy();
    }
}
