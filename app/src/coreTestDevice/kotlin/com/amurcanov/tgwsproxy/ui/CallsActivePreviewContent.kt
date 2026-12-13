package com.amurcanov.tgwsproxy.ui

import androidx.compose.foundation.layout.*
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

/** Instrumentation and design preview only. The running app always reads CallRouteService. */
@Composable
fun CallsActivePreviewContent() {
    TgWsProxyTheme {
        Surface(color = MaterialTheme.colorScheme.background, modifier = Modifier.fillMaxSize()) {
            Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("Подключение", style = MaterialTheme.typography.headlineSmall)
                CallsSummaryCard("rstream · Личный профиль", RouteUi("active", routed = true, busy = true),
                    onManage = {}, onEnable = {}, onStop = {}, onTelegram = {})
            }
        }
    }
}
