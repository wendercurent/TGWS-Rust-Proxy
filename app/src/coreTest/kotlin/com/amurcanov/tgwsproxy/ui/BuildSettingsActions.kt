package com.amurcanov.tgwsproxy.ui

import android.content.Intent
import android.os.Build
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Call
import androidx.compose.material.icons.filled.Tune
import androidx.compose.runtime.Composable
import androidx.compose.ui.platform.LocalContext
import dev.wendercurent.tgws.turndiag.TurnProbeActivity

@Composable
internal fun BuildSettingsActions() {
    if (Build.VERSION.SDK_INT < 26) return
    val openCalls = callsLauncher()
    CallOption(Icons.Default.Call, "Звонки Telegram", "Профили и настройки подключения") {
        openCalls(false)
    }
}

@Composable
internal fun BuildCallsDiagnostics() {
    if (Build.VERSION.SDK_INT < 26) return
    val context = LocalContext.current
    CallOption(Icons.Default.Tune, "Диагностика звонков", "Проверка протокола TURN для разработчика") {
        context.startActivity(Intent(context, TurnProbeActivity::class.java))
    }
}
