package com.amurcanov.tgwsproxy.ui

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import androidx.core.net.toUri
import android.text.format.Formatter
import android.view.HapticFeedbackConstants
import android.widget.Toast
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import com.amurcanov.tgwsproxy.BuildConfig
import com.amurcanov.tgwsproxy.NativeProxy
import com.amurcanov.tgwsproxy.ProxyController
import com.amurcanov.tgwsproxy.ProxyConnectionState
import com.amurcanov.tgwsproxy.ProxyService
import com.amurcanov.tgwsproxy.RouteMode
import com.amurcanov.tgwsproxy.SettingsStore
import com.amurcanov.tgwsproxy.parseProxyPort
import com.amurcanov.tgwsproxy.LifecyclePreferences
import com.amurcanov.tgwsproxy.validBindIp
import com.amurcanov.tgwsproxy.Ws80SuggestionTarget
import com.amurcanov.tgwsproxy.R
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject

internal fun connectionLabel(state: ProxyConnectionState): Int = when (state) {
    // The native state also covers idle client sockets with no recent traffic.
    ProxyConnectionState.CONNECTING -> R.string.status_upstream_connecting
    ProxyConnectionState.DEGRADED -> R.string.status_degraded
    ProxyConnectionState.NO_AVAILABLE_ROUTE -> R.string.status_user_failed
    ProxyConnectionState.LISTENING -> R.string.notification_waiting_telegram
    ProxyConnectionState.UPSTREAM_VERIFIED -> R.string.status_upstream_verified
    ProxyConnectionState.RELAYING_BYTES -> R.string.status_user_connected
    ProxyConnectionState.STOPPED -> R.string.status_user_disconnected
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun ConnectionTab(
    settingsStore: SettingsStore,
    visible: Boolean,
    onOpenWs80Settings: () -> Unit = {}
) {
    val context = LocalContext.current
    val view = LocalView.current
    val lifecycleOwner = LocalLifecycleOwner.current
    val isRunning by ProxyService.isRunning.collectAsStateWithLifecycle()
    val activeProxyLink by ProxyService.activeProxyLink.collectAsStateWithLifecycle()
    val ready = activeProxyLink != null
    val starting by ProxyService.startupInProgress.collectAsStateWithLifecycle()
    val startupError by ProxyService.startupError.collectAsStateWithLifecycle()
    val connectionState by ProxyService.connectionState.collectAsStateWithLifecycle()
    val ws80SuggestionTarget by ProxyService.ws80SuggestionTarget.collectAsStateWithLifecycle()
    val ws80Never by settingsStore.ws80SuggestionNever.collectAsStateWithLifecycle(initialValue = false)
    val ws80DismissedUntil by settingsStore.ws80SuggestionDismissedUntil.collectAsStateWithLifecycle(initialValue = 0L)
    val savedCfPlainWs80 by settingsStore.cfPlainWs80.collectAsStateWithLifecycle(initialValue = false)
    val savedCfWs80Wifi by settingsStore.cfWs80Wifi.collectAsStateWithLifecycle(initialValue = false)
    val isSettingsReady by settingsStore.isReady.collectAsStateWithLifecycle(initialValue = false)
    val savedPort by settingsStore.port.collectAsStateWithLifecycle(initialValue = BuildConfig.DEFAULT_PROXY_PORT.toString())
    val savedBindIp by settingsStore.bindIp.collectAsStateWithLifecycle(initialValue = "127.0.0.1")
    val cfEnabled by settingsStore.cfproxyEnabled.collectAsStateWithLifecycle(initialValue = true)
    val mode by settingsStore.routeMode.collectAsStateWithLifecycle(initialValue = null)
    val pool by settingsStore.poolSize.collectAsStateWithLifecycle(initialValue = 4)
    val savedSecretKey by settingsStore.secrets.saved.collectAsStateWithLifecycle(initialValue = "")

    val routeMode = mode
    if (!isSettingsReady || routeMode == null) {
        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            CircularProgressIndicator(Modifier.size(24.dp), strokeWidth = 2.dp)
        }
        return
    }

    var dispatching by remember { mutableStateOf(false) }
    var stopping by remember { mutableStateOf(false) }
    var dispatchError by remember { mutableStateOf<String?>(null) }
    var applyMode by rememberSaveable { mutableStateOf("packages") }
    val sessionTraffic by ProxyService.sessionTraffic.collectAsStateWithLifecycle()
    val networkAvailable by ProxyService.networkAvailable.collectAsStateWithLifecycle()

    val active = dispatching || starting || isRunning
    val error = dispatchError ?: startupError
    val status = when {
        dispatching || starting -> stringResource(R.string.status_user_connecting)
        stopping -> stringResource(R.string.flight_stopping)
        !active && error != null -> stringResource(R.string.status_user_failed)
        !active -> stringResource(R.string.status_user_disconnected)
        !networkAvailable -> stringResource(R.string.status_user_no_network)
        else -> stringResource(connectionLabel(connectionState))
    }
    val colors = MaterialTheme.colorScheme
    val statusColor = when {
        !active && error != null -> colors.error
        active && !networkAvailable -> colors.error
        !ready -> colors.onSurface
        connectionState == ProxyConnectionState.NO_AVAILABLE_ROUTE -> colors.error
        connectionState == ProxyConnectionState.RELAYING_BYTES -> colors.primary
        else -> colors.onSurface
    }
    val statusDetail = when {
        !active && error != null -> error.ifBlank { stringResource(R.string.status_user_failed_hint) }
        ready && !stopping && !networkAvailable -> stringResource(R.string.status_user_no_network_hint)
        ready && !stopping && connectionState == ProxyConnectionState.NO_AVAILABLE_ROUTE ->
            stringResource(R.string.info_routes_unavailable_hint)
        else -> null
    }

    val fallbackError = stringResource(R.string.notification_start_failed)

    BoxWithConstraints(Modifier.fillMaxSize(), contentAlignment = Alignment.TopCenter) {
        val compactHeight = maxHeight < 380.dp
        Column(
            modifier = Modifier.widthIn(max = 540.dp).fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            Text(
                stringResource(R.string.nav_proxy),
                style = MaterialTheme.typography.headlineSmall,
                modifier = Modifier.heightIn(min = 48.dp).padding(top = 8.dp, end = 56.dp)
            )
            ConnectionHero(active, ready, stopping, status, statusColor, statusDetail, visible, compactHeight) {
                if (!dispatching && !starting && !stopping) {
                    view.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                    dispatchError = null
                    if (isRunning) {
                        stopping = true
                        lifecycleOwner.lifecycleScope.launch {
                            try {
                                ProxyController.stop(context)
                                withTimeoutOrNull(7000) { ProxyService.isRunning.first { !it } }
                            } catch (cancelled: CancellationException) {
                                throw cancelled
                            } catch (_: Exception) {
                                Toast.makeText(context, R.string.flight_stop_failed, Toast.LENGTH_SHORT).show()
                            } finally {
                                stopping = false
                            }
                        }
                    } else {
                        dispatching = true
                        val previousError = ProxyService.startupError.value
                        lifecycleOwner.lifecycleScope.launch {
                            try {
                                val dispatched = ProxyController.startFromSavedSettings(context, showInvalidPortToast = true)
                                if (!dispatched) {
                                    dispatchError = context.getString(
                                        when {
                                            parseProxyPort(savedPort) == null -> R.string.invalid_port
                                            !validBindIp(savedBindIp) -> R.string.invalid_bind_ip
                                            else -> R.string.preference_write_failed
                                        }
                                    )
                                } else if (withTimeoutOrNull(7000) {
                                        combine(ProxyService.startupInProgress, ProxyService.isRunning, ProxyService.startupError) {
                                            busy, running, failure -> busy || running || (failure != null && failure != previousError)
                                        }.first { it }
                                    } == null) {
                                    dispatchError = fallbackError
                                }
                            } catch (cancelled: CancellationException) {
                                throw cancelled
                            } catch (_: Exception) {
                                dispatchError = fallbackError
                            } finally {
                                dispatching = false
                            }
                        }
                    }
                }
            }

            AppSectionCard(
                contentPadding = PaddingValues(12.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Button(
                    onClick = {
                        val url = ProxyService.activeProxyLink.value ?: return@Button
                        if (applyMode == "packages") applyToTelegramPackages(context, url)
                        else openTelegram(context, url)
                    },
                    enabled = ready && !stopping,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                    shape = RoundedCornerShape(16.dp),
                    colors = ButtonDefaults.buttonColors(
                        containerColor = MaterialTheme.colorScheme.primaryContainer,
                        contentColor = MaterialTheme.colorScheme.onPrimaryContainer
                    )
                ) { Text(stringResource(R.string.apply_in_telegram)) }
                Row(
                    Modifier.fillMaxWidth().selectableGroup(),
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    val largeText = LocalDensity.current.fontScale >= 1.2f
                    ModeChip(
                        label = stringResource(R.string.telegram_apply_apps),
                        selected = applyMode == "packages",
                        modifier = Modifier.weight(if (largeText) 1.25f else 1f)
                    ) { applyMode = "packages" }
                    ModeChip(
                        label = stringResource(R.string.telegram_apply_link),
                        selected = applyMode == "link",
                        modifier = Modifier.weight(if (largeText) 0.75f else 1f)
                    ) { applyMode = "link" }
                    IconButton(
                        modifier = Modifier.size(48.dp),
                        enabled = !dispatching && !starting && !stopping && (ready || savedSecretKey.isNotEmpty()),
                        onClick = {
                            lifecycleOwner.lifecycleScope.launch {
                                val url = try {
                                    ProxyService.activeProxyLink.value ?: run {
                                        if (!LifecyclePreferences.awaitPending()) return@run null
                                        val saved = settingsStore.listenerSettings().link()
                                        ProxyService.activeProxyLink.value ?: saved.takeUnless {
                                            ProxyService.startupInProgress.value || ProxyService.isRunning.value
                                        }
                                    }
                                } catch (cancelled: CancellationException) {
                                    throw cancelled
                                } catch (_: Exception) {
                                    null
                                }
                                if (url == null || stopping || dispatching) {
                                    Toast.makeText(context, R.string.preference_write_failed, Toast.LENGTH_SHORT).show()
                                    return@launch
                                }
                                val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as android.content.ClipboardManager
                                val clip = android.content.ClipData.newPlainText("Proxy", url)
                                if (android.os.Build.VERSION.SDK_INT >= 24) {
                                    clip.description.extras = android.os.PersistableBundle().apply {
                                        putBoolean("android.content.extra.IS_SENSITIVE", true)
                                    }
                                }
                                clipboard.setPrimaryClip(clip)
                                Toast.makeText(context, R.string.copied, Toast.LENGTH_SHORT).show()
                            }
                        }
                    ) {
                        Icon(Icons.Default.ContentCopy, stringResource(R.string.copy_proxy_link),
                            tint = MaterialTheme.colorScheme.primary)
                    }
                }
                ProxyFacts(routeMode != RouteMode.MANUAL || cfEnabled, pool, savedPort, sessionTraffic?.total)
            }
            BuildCallsCard(visible)

            val ws80RelevantAlreadyEnabled = when (ws80SuggestionTarget) {
                Ws80SuggestionTarget.CELLULAR -> savedCfPlainWs80
                Ws80SuggestionTarget.WIFI -> savedCfWs80Wifi
                Ws80SuggestionTarget.NONE -> true
            }
            if (routeMode == RouteMode.MANUAL && ws80SuggestionTarget != Ws80SuggestionTarget.NONE && !ws80RelevantAlreadyEnabled && !ws80Never && System.currentTimeMillis() >= ws80DismissedUntil) {
                val suggestTitleRes = if (ws80SuggestionTarget == Ws80SuggestionTarget.WIFI) {
                    R.string.ws80_suggest_wifi_title
                } else {
                    R.string.ws80_suggest_title
                }
                val suggestMessageRes = if (ws80SuggestionTarget == Ws80SuggestionTarget.WIFI) {
                    R.string.ws80_suggest_wifi_message
                } else {
                    R.string.ws80_suggest_message
                }
                AppSectionCard(
                    contentPadding = PaddingValues(14.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Text(
                        text = stringResource(suggestTitleRes),
                        style = MaterialTheme.typography.titleSmall,
                        fontWeight = FontWeight.SemiBold,
                        color = MaterialTheme.colorScheme.onSurface
                    )
                    Text(
                        text = stringResource(suggestMessageRes),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant
                    )
                    FlowRow(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp)
                    ) {
                        Button(
                            onClick = {
                                ProxyService.clearWs80Suggestion(context)
                                onOpenWs80Settings()
                            },
                            shape = RoundedCornerShape(14.dp)
                        ) {
                            Text(stringResource(R.string.ws80_suggest_open_settings))
                        }
                        OutlinedButton(
                            onClick = {
                                ProxyService.clearWs80Suggestion(context)
                                lifecycleOwner.lifecycleScope.launch {
                                    settingsStore.dismissWs80SuggestionUntil(
                                        System.currentTimeMillis() + com.amurcanov.tgwsproxy.Ws80SuggestionPolicy.DISMISS_COOLDOWN_MS
                                    )
                                }
                            },
                            shape = RoundedCornerShape(14.dp)
                        ) {
                            Text(stringResource(R.string.ws80_suggest_later))
                        }
                    }
                    TextButton(
                        onClick = {
                            ProxyService.clearWs80Suggestion(context)
                            lifecycleOwner.lifecycleScope.launch {
                                settingsStore.setWs80SuggestionNever(true)
                            }
                        },
                        contentPadding = PaddingValues(horizontal = 4.dp, vertical = 0.dp)
                    ) {
                        Text(
                            text = stringResource(R.string.ws80_suggest_never),
                            style = MaterialTheme.typography.labelMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                }
            }
            RouteSettingsPanel(
                settingsStore, routeMode, ready, connectionState == ProxyConnectionState.DEGRADED
            )
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun RouteSettingsPanel(
    settings: SettingsStore,
    mode: RouteMode,
    running: Boolean,
    limitedRoutes: Boolean,
) {
    val sticky by settings.stickyRouting.collectAsStateWithLifecycle(initialValue = true)
    var expanded by rememberSaveable { mutableStateOf(false) }
    var snapshot by remember { mutableStateOf<JSONObject?>(null) }
    val context = LocalContext.current
    val scope = rememberCoroutineScope()

    suspend fun readSnapshot() {
        snapshot = withContext(Dispatchers.IO) {
            runCatching { NativeProxy.routeDiagnostics()?.let(::JSONObject) }.getOrNull()
        }
    }

    LaunchedEffect(expanded, running) {
        snapshot = null
        if (expanded && running) readSnapshot()
    }

    AppSectionCard(contentPadding = PaddingValues(horizontal = 16.dp, vertical = 8.dp)) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            TextButton(onClick = { expanded = !expanded }, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)) {
                Column(Modifier.weight(1f)) {
                    Text(stringResource(R.string.route_panel_title))
                    Text(
                        stringResource(mode.label),
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        style = MaterialTheme.typography.labelMedium
                    )
                }
                Icon(if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore, contentDescription = null)
            }
            if (expanded) {
                if (running && limitedRoutes) {
                    Text(
                        stringResource(R.string.status_degraded),
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        style = MaterialTheme.typography.bodySmall
                    )
                }
                if (mode == RouteMode.MANUAL) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Column(Modifier.weight(1f)) {
                            Text(
                                stringResource(if (sticky) R.string.route_automatic else R.string.route_configured_order),
                                style = MaterialTheme.typography.titleSmall
                            )
                            Text(stringResource(R.string.route_policy_help), style = MaterialTheme.typography.bodySmall)
                        }
                        Switch(
                            checked = sticky,
                            onCheckedChange = { enabled ->
                                scope.launch { settings.saveStickyRouting(enabled) }
                            },
                            enabled = !running,
                            modifier = Modifier.padding(start = 12.dp)
                        )
                    }
                } else {
                    Text(
                        stringResource(mode.description),
                        style = MaterialTheme.typography.bodyMedium
                    )
                }
                snapshot?.let { details ->
                    val network = when (details.optInt("network")) {
                        1 -> stringResource(R.string.route_network_wifi)
                        2 -> stringResource(R.string.route_network_mobile)
                        3, 4 -> stringResource(R.string.route_network_other)
                        else -> stringResource(R.string.route_network_unknown)
                    }
                    Text(stringResource(R.string.route_sessions, network, details.optInt("active")),
                        style = MaterialTheme.typography.bodySmall)
                    FallbackLine(details.optJSONObject("cloudflare"), R.string.route_cf_family)
                    FallbackLine(details.optJSONObject("worker"), R.string.route_worker_family)
                    if (!details.isNull("lastPayloadSeconds")) {
                        Text(stringResource(R.string.route_last_payload, details.optLong("lastPayloadSeconds")),
                            style = MaterialTheme.typography.bodySmall)
                    }
                    details.optJSONObject("lastChange")?.let { change ->
                        val reason = when (change.optString("reason")) {
                            "previous_unhealthy" -> R.string.route_reason_previous_unhealthy
                            "sustained" -> R.string.route_reason_sustained
                            "tls_recovered" -> R.string.route_reason_tls_recovered
                            "slow_replies" -> R.string.route_reason_slow
                            "tls_unavailable" -> R.string.route_reason_tls_failed
                            else -> R.string.route_reason_first_response
                        }
                        Text(stringResource(R.string.route_last_change, change.optInt("dc"),
                            routeKind(change), stringResource(reason)),
                            style = MaterialTheme.typography.bodySmall)
                    }
                    RecentMediaRoutes(details)
                    val routes = details.optJSONArray("routes")
                    if (routes == null || routes.length() == 0) {
                        Text(stringResource(R.string.route_waiting_for_data), style = MaterialTheme.typography.bodySmall)
                    } else {
                        repeat(routes.length()) { index ->
                            val entry = routes.optJSONObject(index) ?: return@repeat
                            val dc = if (entry.optBoolean("media")) -entry.optInt("dc") else entry.optInt("dc")
                            val kind = routeKind(entry)
                            val status = when (entry.optString("state")) {
                                "Healthy" -> stringResource(R.string.route_state_healthy)
                                "Degraded" -> stringResource(R.string.status_degraded)
                                "Cooldown", "Unavailable" -> stringResource(R.string.route_state_cooldown)
                                else -> stringResource(R.string.status_upstream_connecting)
                            }
                            Text(stringResource(R.string.route_preference_item, dc, kind, status),
                                style = MaterialTheme.typography.bodySmall)
                        }
                    }
                }
                if (running && snapshot == null) {
                    Text(stringResource(R.string.route_waiting_for_data), style = MaterialTheme.typography.bodySmall)
                }
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    TextButton(enabled = running, onClick = { scope.launch { readSnapshot() } }) {
                        Text(stringResource(R.string.route_refresh))
                    }
                    TextButton(enabled = running, onClick = {
                        scope.launch {
                            val accepted = withContext(Dispatchers.IO) { NativeProxy.retryFailedRoutes() }
                            Toast.makeText(context, if (accepted) R.string.route_retry_accepted else R.string.route_retry_limited,
                                Toast.LENGTH_SHORT).show()
                            readSnapshot()
                        }
                    }) { Text(stringResource(R.string.route_retry)) }
                }
            }
        }
    }
}

@Composable
private fun RecentMediaRoutes(details: JSONObject) {
    val sessions = details.optJSONArray("mediaSessions") ?: return
    // Only completed media sessions, never endpoint strings or user-controlled domains.
    repeat(minOf(3, sessions.length())) { index ->
        val session = sessions.optJSONObject(index) ?: return@repeat
        val transport = stringResource(mediaRouteLabel(session))
        val dc = session.optInt("dc")
        val metric = if (session.optBoolean("hasMtprotoResponse") && !session.isNull("firstResponseMs")) {
            stringResource(R.string.route_media_reply, session.optLong("firstResponseMs"))
        } else {
            stringResource(R.string.route_media_no_reply)
        }
        Text(stringResource(R.string.route_media_result, dc, transport, metric), style = MaterialTheme.typography.bodySmall)
    }
}

internal fun mediaRouteLabel(entry: JSONObject): Int {
    val secure = entry.opt("secure") as? Boolean ?: return R.string.route_transport_unknown
    return when (entry.optString("transport")) {
        "DirectWss" -> if (secure) R.string.route_direct_wss else R.string.route_direct_ws
        "CfWss443" -> if (secure) R.string.route_cf_wss else R.string.route_transport_unknown
        "CfWs80" -> if (!secure) R.string.route_cf_ws else R.string.route_transport_unknown
        "WorkerWss443" -> if (secure) R.string.route_worker_wss else R.string.route_transport_unknown
        "WorkerWs80" -> if (!secure) R.string.route_worker_ws else R.string.route_transport_unknown
        "CfH2Media" -> if (secure) R.string.route_h2_media else R.string.route_transport_unknown
        "TcpFallback" -> R.string.route_mtproto_tcp
        else -> R.string.route_transport_unknown
    }
}

@Composable
private fun FallbackLine(entry: JSONObject?, title: Int) {
    if (entry == null) return
    val state = entry.optString("state")
    val failure = entry.optString("lastFailure")
    if (state == "closed" && (failure.isEmpty() || failure == "none")) return
    val status = when (state) {
        "open" -> stringResource(R.string.route_cf_state_open)
        "half_open" -> stringResource(R.string.route_cf_state_half_open)
        else -> stringResource(R.string.route_cf_state_closed)
    }
    val reason = when (failure) {
        "timeout" -> stringResource(R.string.route_failure_timeout)
        "dns" -> stringResource(R.string.route_failure_dns)
        "tcp" -> stringResource(R.string.route_failure_tcp)
        "tls" -> stringResource(R.string.route_failure_tls)
        "websocket" -> stringResource(R.string.route_failure_websocket)
        "transport" -> stringResource(R.string.route_failure_transport)
        "other" -> stringResource(R.string.route_failure_other)
        else -> null
    }
    Text(
        if (reason == null) stringResource(R.string.route_fallback_status, stringResource(title), status)
        else stringResource(R.string.route_fallback_status_reason, stringResource(title), status, reason),
        style = MaterialTheme.typography.bodySmall
    )
}

@Composable
private fun routeKind(entry: JSONObject): String = stringResource(routeLabel(entry))

// The native route name identifies a family. Only the candidate records its actual transport.
internal fun routeLabel(entry: JSONObject): Int {
    val kind = entry.optString("kind")
    if (kind == "Tcp") return R.string.route_mtproto_tcp
    val secure = entry.opt("secure") as? Boolean ?: return R.string.route_transport_unknown
    return when (kind) {
        "DirectWss" -> if (secure) R.string.route_direct_wss else R.string.route_direct_ws
        "CfWss" -> if (secure) R.string.route_cf_wss else R.string.route_cf_ws
        "WorkerWss" -> if (secure) R.string.route_worker_wss else R.string.route_worker_ws
        else -> R.string.route_transport_unknown
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ProxyFacts(cfEnabled: Boolean, pool: Int, port: String, transferred: Long?) {
    val context = LocalContext.current
    FlowRow(
        modifier = Modifier.fillMaxWidth().padding(horizontal = 5.dp),
        horizontalArrangement = Arrangement.spacedBy(9.dp, Alignment.CenterHorizontally),
        verticalArrangement = Arrangement.spacedBy(3.dp)
    ) {
        val facts = listOf(
            if (cfEnabled) "CF" else stringResource(R.string.direct_mode),
            stringResource(R.string.pool_short, pool),
            stringResource(R.string.port_short, port),
            transferred?.let { stringResource(R.string.session_total_label, Formatter.formatShortFileSize(context, it)) }
                ?: "v${BuildConfig.VERSION_NAME}"
        )
        facts.forEach { fact ->
            Text(fact, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}

@Composable
private fun ModeChip(
    label: String,
    selected: Boolean,
    modifier: Modifier = Modifier,
    onClick: () -> Unit
) {
    val colors = MaterialTheme.colorScheme
    Box(
        modifier = modifier.heightIn(min = 48.dp)
            .clip(RoundedCornerShape(14.dp))
            .background(if (selected) colors.surfaceVariant else colors.surface)
            .selectable(selected, role = Role.RadioButton, onClick = onClick)
            .padding(horizontal = 6.dp, vertical = 6.dp),
        contentAlignment = Alignment.Center
    ) {
        Text(
            label,
            style = MaterialTheme.typography.labelLarge,
            color = if (selected) colors.primary else colors.onSurfaceVariant,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal
        )
    }
}

internal val telegramPackages = listOf(
    "org.telegram.messenger",
    "org.telegram.messenger.web",
    "org.telegram.messenger.beta",
    "com.radolyn.ayugram",
    "com.exteragram.messenger",
    "org.telegram.plus",
    "ir.ilmili.telegraph",
    "org.telegram.BifToGram",
    "tw.nekomimi.nekogram",
    "xyz.nextalone.nagram",
    "uz.unnarsx.cherrygram",
    "org.telegram.mdgram",
    "org.forkclient.messenger.beta",
    "app.nicegram",
    "top.qwq2333.nullgram",
    "com.iMe.android",
    "ru.dahl.messenger",
    "com.scriptsaz.litegram",
    "org.thunderdog.challegram"
)

private fun applyToTelegramPackages(context: Context, url: String) {
    val pm = context.packageManager
    val availablePackages = telegramPackages.filter {
        try {
            pm.getPackageInfo(it, 0)
            true
        } catch (e: PackageManager.NameNotFoundException) {
            false
        }
    }

    if (availablePackages.isEmpty()) {
        Toast.makeText(context, "Клиенты не найдены", Toast.LENGTH_SHORT).show()
        return
    }

    val targetedIntents = availablePackages.map { pkg ->
        Intent(Intent.ACTION_VIEW, url.toUri()).apply {
            setPackage(pkg)
        }
    }

    if (targetedIntents.size == 1) {
        val intent = targetedIntents.first().apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        try {
            context.startActivity(intent)
        } catch (e: Exception) {
            Toast.makeText(context, "Ошибка при открытии клиента", Toast.LENGTH_SHORT).show()
        }
    } else {
        val chooserIntent = Intent.createChooser(targetedIntents.first(), "Выберите клиент")
        chooserIntent.putExtra(Intent.EXTRA_INITIAL_INTENTS, targetedIntents.drop(1).toTypedArray())
        chooserIntent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        try {
            context.startActivity(chooserIntent)
        } catch (e: Exception) {
            Toast.makeText(context, "Ошибка при выборе клиента", Toast.LENGTH_SHORT).show()
        }
    }
}
