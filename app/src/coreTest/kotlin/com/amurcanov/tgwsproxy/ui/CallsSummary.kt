package com.amurcanov.tgwsproxy.ui

import androidx.annotation.RequiresApi
import android.content.Context
import android.content.Intent
import android.os.Build
import android.widget.Toast
import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Call
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import dev.wendercurent.tgws.turndiag.CallRouteService
import dev.wendercurent.tgws.turndiag.OfficialTelegram
import dev.wendercurent.tgws.turndiag.PersonalProfiles
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.withContext

internal data class RouteUi(
    val state: String = "idle",
    val routed: Boolean = false,
    val busy: Boolean = false,
    val trial: Boolean = false,
    val reason: String = "",
    val elapsed: Long = 0,
    val tx: Long = 0,
    val rx: Long = 0,
    val session: Long = 0,
    val owner: String = "",
) {
    companion object {
        @RequiresApi(26)
        fun read(): RouteUi {
            val value = CallRouteService.snapshot()
            return RouteUi(value.state, value.routed, value.active, value.mode == "trial", value.reason,
                value.elapsedSeconds, value.txBytes, value.rxBytes, value.sessionId, value.profileId)
        }
    }

    val title: String get() = when {
        state == "stopping" -> "Отключение звонков…"
        routed && trial -> "Идёт короткая проверка"
        routed -> "Маршрут звонков включён"
        state == "connecting" || busy -> "Включение маршрута…"
        state == "error" && trial && reason in listOf("time", "quota", "byte_budget") -> "Короткая проверка завершена"
        state == "error" -> "Маршрут звонков выключен"
        else -> "Звонки выключены"
    }
}

internal fun openOfficialTelegram(context: Context) {
    val intent = OfficialTelegram.installed(context)?.let { context.packageManager.getLaunchIntentForPackage(it) }
    if (intent != null) {
        try {
            context.startActivity(intent)
            return
        } catch (_: RuntimeException) { }
    }
    Toast.makeText(context, "Откройте официальный Telegram или установите его на телефон.", Toast.LENGTH_LONG).show()
}

internal fun providerName(value: String): String = when (value) {
    "rstream" -> "rstream"
    "expressturn" -> "ExpressTURN"
    "cloudflare" -> "Cloudflare"
    "xirsys" -> "Xirsys"
    else -> "TURN"
}

@RequiresApi(26)
internal fun accessLabel(info: PersonalProfiles.Info): String = when (info.kind) {
    "rstream" -> "Личный проект"
    "static" -> "Данные сервера"
    else -> "Импортированный доступ"
}

@Composable
internal fun BuildCallsCard(visible: Boolean) {
    if (Build.VERSION.SDK_INT < 26) return
    val context = LocalContext.current
    val owner = LocalLifecycleOwner.current
    var profiles by remember { mutableStateOf(emptyList<PersonalProfiles.Info>()) }
    var route by remember { mutableStateOf(RouteUi()) }
    var readError by remember { mutableStateOf(false) }
    var loaded by remember { mutableStateOf(false) }
    LaunchedEffect(owner, visible) {
        if (!visible) return@LaunchedEffect
        owner.lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            try {
                profiles = withContext(Dispatchers.IO) { PersonalProfiles(context).list() }
                readError = false
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                readError = true
            } finally { loaded = true }
            while (isActive) {
                route = RouteUi.read()
                delay(700)
            }
        }
    }
    val openCalls = callsLauncher()
    val displayedSession = route.session
    val selected = profiles.firstOrNull { it.selected }
    val shown = if (route.busy) profiles.firstOrNull { it.id == route.owner } else selected
    val label = when {
        route.busy && route.trial -> "Короткая проверка"
        shown == null -> ""
        route.busy -> "Сейчас используется · " + shown.name
        else -> "Выбран · " + shown.name
    }
    CallsSummaryCard(label, if (!route.busy && route.owner != selected?.id) RouteUi() else route, loaded, readError,
        nextProfile = selected?.takeIf { route.busy && it.id != route.owner }?.name,
        update = if (selected != null && requiresUpdate(selected)) updatePrompt(selected) else null,
        onManage = { openCalls(false) },
        onEnable = { openCalls(true) },
        onStop = { CallRouteService.stopSession(displayedSession) },
        onTelegram = { openOfficialTelegram(context) })
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun CallsSummaryCard(
    profile: String, route: RouteUi, loaded: Boolean = true, readError: Boolean = false, update: String? = null,
    nextProfile: String? = null,
    onManage: () -> Unit, onEnable: () -> Unit, onStop: () -> Unit, onTelegram: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val configured = profile.isNotEmpty() || route.busy
    AppSectionCard(
        modifier = Modifier.animateContentSize(),
        contentPadding = PaddingValues(horizontal = 18.dp, vertical = 16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Box(Modifier.size(50.dp), contentAlignment = Alignment.Center) {
                Surface(shape = RoundedCornerShape(16.dp), color = colors.secondaryContainer) {
                    Icon(Icons.Default.Call, null, Modifier.padding(11.dp).size(24.dp), tint = colors.onSecondaryContainer)
                }
            }
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(
                    "Звонки Telegram", Modifier.semantics { heading() },
                    style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.SemiBold
                )
                if (loaded) CallStatus(route.title, colors.onSurface, when {
                    route.routed -> colors.primary
                    route.state == "error" -> colors.error
                    else -> colors.outline
                })
            }
        }
        if (!loaded) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
            return@AppSectionCard
        }
        if (route.state == "error" && !route.busy) {
            Text(routeMessage(route.reason), color = colors.error, style = MaterialTheme.typography.bodyMedium)
        }
        if (readError) {
            Text("Не удалось открыть сохранённые профили.", color = colors.error, style = MaterialTheme.typography.bodyMedium)
        } else if (!configured) {
            Body("Для звонков подключите свой профиль. Основной прокси работает и без него.")
        } else {
            if (profile.isNotBlank() && !route.trial) CompactProfileName(profile)
            if (nextProfile != null) CompactProfileName("Далее · $nextProfile")
            if (!route.busy && update != null) Body(update)
        }
        val action = when {
            route.state == "stopping" -> "Отключение…"
            route.routed -> "Выключить звонки"
            route.busy -> "Отменить подключение"
            readError -> "Открыть настройки"
            !configured -> "Настроить звонки"
            update != null -> "Профили и настройки"
            else -> "Включить звонки"
        }
        FilledTonalButton(
            onClick = when {
                route.busy -> onStop
                readError || !configured || update != null -> onManage
                else -> onEnable
            },
            enabled = route.state != "stopping",
            modifier = Modifier.fillMaxWidth().heightIn(min = 52.dp),
            shape = RoundedCornerShape(18.dp),
        ) { Text(action) }
        if (configured && ((!readError && update == null) || route.busy)) {
            FlowRow(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceEvenly
            ) {
                if (route.routed && route.state != "stopping") {
                    TextButton(onClick = onTelegram) { Text("Открыть Telegram") }
                }
                TextButton(onClick = onManage) { Text("Профили и настройки") }
            }
        }
    }
}

@Composable
private fun CallStatus(status: String, textColor: Color, indicatorColor: Color) {
    Row(
        modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp)
    ) {
        Box(Modifier.size(7.dp).background(indicatorColor, CircleShape))
        Text(status, style = MaterialTheme.typography.bodyMedium, color = textColor)
    }
}
