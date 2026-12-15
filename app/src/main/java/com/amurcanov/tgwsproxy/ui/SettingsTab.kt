package com.amurcanov.tgwsproxy.ui

import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.input.ImeAction
import com.amurcanov.tgwsproxy.LifecyclePreferences
import com.amurcanov.tgwsproxy.RouteMode
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.ActivityNotFoundException
import androidx.core.net.toUri
import android.os.PowerManager
import android.widget.Toast
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Cloud
import androidx.compose.material.icons.filled.ExpandLess
import androidx.compose.material.icons.filled.ExpandMore
import androidx.compose.material.icons.filled.PowerSettingsNew
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.Public
import androidx.compose.material.icons.filled.Layers
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.amurcanov.tgwsproxy.ProxyService
import com.amurcanov.tgwsproxy.R
import com.amurcanov.tgwsproxy.BuildConfig
import com.amurcanov.tgwsproxy.SettingsStore
import com.amurcanov.tgwsproxy.isLocalBind
import com.amurcanov.tgwsproxy.validBindIp
import com.amurcanov.tgwsproxy.parseProxyPort
import kotlinx.coroutines.launch

fun openTelegram(context: Context, url: String) {
    try {
        val intent = Intent(Intent.ACTION_VIEW, url.toUri())
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        context.startActivity(intent)
    } catch (_: ActivityNotFoundException) {
        Toast.makeText(
            context,
            com.amurcanov.tgwsproxy.R.string.telegram_not_found,
            Toast.LENGTH_SHORT
        ).show()
    }
}

private data class ProxyDraft(
    val isDcAuto: Boolean,
    val dc1Text: String,
    val dc2Text: String,
    val dc3Text: String,
    val dc4Text: String,
    val dc5Text: String,
    val dc203Text: String,
    val dc1mText: String,
    val dc2mText: String,
    val dc3mText: String,
    val dc4mText: String,
    val dc5mText: String,
    val dc203mText: String,
    val experimentalMode: Boolean,
    val bindIpText: String,
    val portText: String,
    val selectedPoolSize: Int,
    val cfEnabled: Boolean,
    val customCfDomainEnabled: Boolean,
    val customCfDomain: String,
    val selectedBufferKb: Int,
    val workerDomains: String,
    val cfPlainWs80: Boolean,
    val cfWs80Wifi: Boolean,
    val cfH2Media: Boolean,
) {
    suspend fun persist(store: SettingsStore) = store.saveAll(
        isDcAuto, dc1Text, dc2Text, dc3Text, dc4Text, dc5Text, dc203Text,
        dc1mText, dc2mText, dc3mText, dc4mText, dc5mText, dc203mText,
        experimentalMode, bindIpText, portText, selectedPoolSize,
        cfEnabled, customCfDomainEnabled, customCfDomain,
        selectedBufferKb, workerDomains, cfPlainWs80, cfWs80Wifi, cfH2Media
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsTab(settingsStore: SettingsStore, openWs80RequestId: Int = 0) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val isRunning by ProxyService.isRunning.collectAsStateWithLifecycle()
    val starting by ProxyService.startupInProgress.collectAsStateWithLifecycle()
    val routeMode by settingsStore.routeMode.collectAsStateWithLifecycle(initialValue = RouteMode.AUTO)

    val isReady by settingsStore.isReady.collectAsStateWithLifecycle(initialValue = false)
    val isExperimental by settingsStore.isExperimentalMode.collectAsStateWithLifecycle(initialValue = false)

    val savedIsDcAuto by settingsStore.isDcAuto.collectAsStateWithLifecycle(initialValue = true)
    val savedDc1 by settingsStore.dc1.collectAsStateWithLifecycle(initialValue = "")
    val savedDc2 by settingsStore.dc2.collectAsStateWithLifecycle(initialValue = SettingsStore.DEFAULT_DIRECT_DC2_IP)
    val savedDc3 by settingsStore.dc3.collectAsStateWithLifecycle(initialValue = "")
    val savedDc4 by settingsStore.dc4.collectAsStateWithLifecycle(initialValue = SettingsStore.DEFAULT_DIRECT_DC4_IP)
    val savedDc5 by settingsStore.dc5.collectAsStateWithLifecycle(initialValue = "")
    val savedDc203 by settingsStore.dc203.collectAsStateWithLifecycle(initialValue = "")
    val savedDc1m by settingsStore.dc1m.collectAsStateWithLifecycle(initialValue = "")
    val savedDc2m by settingsStore.dc2m.collectAsStateWithLifecycle(initialValue = "")
    val savedDc3m by settingsStore.dc3m.collectAsStateWithLifecycle(initialValue = "")
    val savedDc4m by settingsStore.dc4m.collectAsStateWithLifecycle(initialValue = "")
    val savedDc5m by settingsStore.dc5m.collectAsStateWithLifecycle(initialValue = "")
    val savedDc203m by settingsStore.dc203m.collectAsStateWithLifecycle(initialValue = "")
    val savedPort by settingsStore.port.collectAsStateWithLifecycle(initialValue = BuildConfig.DEFAULT_PROXY_PORT.toString())
    val savedBindIp by settingsStore.bindIp.collectAsStateWithLifecycle(initialValue = "127.0.0.1")
    val savedPoolSize by settingsStore.poolSize.collectAsStateWithLifecycle(initialValue = 4)
    val savedBufferKb by settingsStore.bufferKb.collectAsStateWithLifecycle(initialValue = 256)
    val savedCfPlainWs80 by settingsStore.cfPlainWs80.collectAsStateWithLifecycle(initialValue = false)
    val savedCfWs80Wifi by settingsStore.cfWs80Wifi.collectAsStateWithLifecycle(initialValue = false)
    val savedCfWs80WifiConsented by settingsStore.cfWs80WifiConsented.collectAsStateWithLifecycle(initialValue = false)
    val savedCfH2Media by settingsStore.cfH2Media.collectAsStateWithLifecycle(initialValue = false)
    val savedWorkerDomains by settingsStore.workerDomains.collectAsStateWithLifecycle(initialValue = "")
    val savedCfEnabled by settingsStore.cfproxyEnabled.collectAsStateWithLifecycle(initialValue = true)
    val savedCustomDomainEnabled by settingsStore.customCfDomainEnabled.collectAsStateWithLifecycle(initialValue = false)
    val savedCustomDomain by settingsStore.customCfDomain.collectAsStateWithLifecycle(initialValue = "")
    val developerMode by settingsStore.developerMode.collectAsStateWithLifecycle(initialValue = false)
    val autoStartOnBoot by settingsStore.autoStartOnBoot.collectAsStateWithLifecycle(initialValue = false)
    val savedSecretKey by settingsStore.secrets.saved.collectAsStateWithLifecycle(initialValue = "")

    if (!isReady) {
        Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            CircularProgressIndicator(
                color = MaterialTheme.colorScheme.primary,
                modifier = Modifier.size(24.dp),
                strokeWidth = 2.dp
            )
        }
        return
    }

    var isDcAuto by rememberSaveable(savedIsDcAuto) { mutableStateOf(savedIsDcAuto) }
    var experimentalMode by rememberSaveable(isExperimental) { mutableStateOf(isExperimental) }
    var dc1Text by rememberSaveable(savedDc1) { mutableStateOf(savedDc1) }
    var dc2Text by rememberSaveable(savedDc2) { mutableStateOf(savedDc2) }
    var dc3Text by rememberSaveable(savedDc3) { mutableStateOf(savedDc3) }
    var dc4Text by rememberSaveable(savedDc4) { mutableStateOf(savedDc4) }
    var dc5Text by rememberSaveable(savedDc5) { mutableStateOf(savedDc5) }
    var dc203Text by rememberSaveable(savedDc203) { mutableStateOf(savedDc203) }
    var dc1mText by rememberSaveable(savedDc1m) { mutableStateOf(savedDc1m) }
    var dc2mText by rememberSaveable(savedDc2m) { mutableStateOf(savedDc2m) }
    var dc3mText by rememberSaveable(savedDc3m) { mutableStateOf(savedDc3m) }
    var dc4mText by rememberSaveable(savedDc4m) { mutableStateOf(savedDc4m) }
    var dc5mText by rememberSaveable(savedDc5m) { mutableStateOf(savedDc5m) }
    var dc203mText by rememberSaveable(savedDc203m) { mutableStateOf(savedDc203m) }

    var portText by rememberSaveable(savedPort) { mutableStateOf(savedPort) }
    var acceptedBindIp by rememberSaveable(savedBindIp) { mutableStateOf(savedBindIp) }
    var bindIpText by rememberSaveable(savedBindIp) { mutableStateOf(savedBindIp) }
    var selectedPoolSize by rememberSaveable(savedPoolSize) { mutableIntStateOf(savedPoolSize) }
    var selectedBufferKb by rememberSaveable(savedBufferKb) { mutableIntStateOf(savedBufferKb) }
    var cfPlainWs80 by rememberSaveable(savedCfPlainWs80) { mutableStateOf(savedCfPlainWs80) }
    var cfWs80Wifi by rememberSaveable(savedCfWs80Wifi) { mutableStateOf(savedCfWs80Wifi) }
    var cfH2Media by rememberSaveable(savedCfH2Media) { mutableStateOf(savedCfH2Media) }
    var confirmWifiWs80Consent by rememberSaveable { mutableStateOf(false) }
    var workerDomains by rememberSaveable(savedWorkerDomains) { mutableStateOf(savedWorkerDomains) }
    var cfEnabled by rememberSaveable(savedCfEnabled) { mutableStateOf(savedCfEnabled) }
    var customCfDomainEnabled by rememberSaveable(savedCustomDomainEnabled) { mutableStateOf(savedCustomDomainEnabled) }
    var customCfDomain by rememberSaveable(savedCustomDomain) { mutableStateOf(savedCustomDomain) }
    fun scheduleSave() {
        val draft = ProxyDraft(
            isDcAuto, dc1Text, dc2Text, dc3Text, dc4Text, dc5Text, dc203Text,
            dc1mText, dc2mText, dc3mText, dc4mText, dc5mText, dc203mText,
            experimentalMode, acceptedBindIp, portText, selectedPoolSize,
            cfEnabled, customCfDomainEnabled, customCfDomain,
            selectedBufferKb, workerDomains, cfPlainWs80, cfWs80Wifi, cfH2Media
        )
        LifecyclePreferences.scheduleSettings(context, draft::persist)
    }

    var showIpSetupDialog by rememberSaveable { mutableStateOf(false) }
    var confirmKeyReplacement by rememberSaveable { mutableStateOf(false) }
    val scrollState = rememberScrollState()
    LaunchedEffect(openWs80RequestId) {
        if (openWs80RequestId > 0) scrollState.scrollTo(0)
    }

    if (confirmWifiWs80Consent) {
        AlertDialog(
            onDismissRequest = { confirmWifiWs80Consent = false },
            title = { Text(stringResource(R.string.settings_cf_ws80_wifi_consent_title)) },
            text = { Text(stringResource(R.string.settings_cf_ws80_wifi_consent_body)) },
            confirmButton = {
                TextButton(
                    enabled = !isRunning,
                    onClick = {
                        confirmWifiWs80Consent = false
                        cfWs80Wifi = true
                        scope.launch { settingsStore.saveCfWs80WifiConsented(true) }
                        scheduleSave()
                    }
                ) {
                    Text(stringResource(R.string.settings_cf_ws80_wifi_consent_confirm))
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmWifiWs80Consent = false }) {
                    Text(stringResource(android.R.string.cancel))
                }
            }
        )
    }

    if (confirmKeyReplacement) {
        AlertDialog(
            onDismissRequest = { confirmKeyReplacement = false },
            title = { Text(stringResource(R.string.flight_rotate_secret)) },
            text = { Text(stringResource(R.string.flight_rotate_secret_body)) },
            confirmButton = {
                TextButton(
                    enabled = !isRunning && !starting,
                    onClick = {
                        confirmKeyReplacement = false
                        LifecyclePreferences.rotateSecret(context)
                    }
                ) { Text(stringResource(R.string.flight_rotate_secret_confirm)) }
            },
            dismissButton = {
                TextButton(onClick = { confirmKeyReplacement = false }) {
                    Text(stringResource(android.R.string.cancel))
                }
            }
        )
    }

    if (showIpSetupDialog) {
        IpSetupDialog(
            isExperimental = experimentalMode,
            onExperimentalChange = { experimentalMode = it; scheduleSave() },
            dc1Text = dc1Text, onDc1Change = { dc1Text = it; scheduleSave() },
            dc2Text = dc2Text, onDc2Change = { dc2Text = it; scheduleSave() },
            dc3Text = dc3Text, onDc3Change = { dc3Text = it; scheduleSave() },
            dc4Text = dc4Text, onDc4Change = { dc4Text = it; scheduleSave() },
            dc5Text = dc5Text, onDc5Change = { dc5Text = it; scheduleSave() },
            dc203Text = dc203Text, onDc203Change = { dc203Text = it; scheduleSave() },
            dc1mText = dc1mText, onDc1mChange = { dc1mText = it; scheduleSave() },
            dc2mText = dc2mText, onDc2mChange = { dc2mText = it; scheduleSave() },
            dc3mText = dc3mText, onDc3mChange = { dc3mText = it; scheduleSave() },
            dc4mText = dc4mText, onDc4mChange = { dc4mText = it; scheduleSave() },
            dc5mText = dc5mText, onDc5mChange = { dc5mText = it; scheduleSave() },
            dc203mText = dc203mText, onDc203mChange = { dc203mText = it; scheduleSave() },
            onDismiss = { showIpSetupDialog = false }
        )
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(scrollState)
            .padding(start = 20.dp, end = 20.dp, top = 18.dp, bottom = 12.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = 48.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = stringResource(com.amurcanov.tgwsproxy.R.string.settings),
                style = MaterialTheme.typography.headlineMedium,
                color = MaterialTheme.colorScheme.onSurface
            )
        }

        RouteModeCard(routeMode, isRunning || starting) { LifecyclePreferences.setRouteMode(context, it) }
        BuildSettingsActions()
        if (routeMode == RouteMode.MANUAL) AdvancedRouteCard(
            running = isRunning || starting,
            cfEnabled = cfEnabled,
            onCfEnabled = { cfEnabled = it; isDcAuto = it; scheduleSave() },
            customEnabled = customCfDomainEnabled,
            onCustomEnabled = { customCfDomainEnabled = it; scheduleSave() },
            customDomain = customCfDomain,
            onCustomDomain = { customCfDomain = it; scheduleSave() },
            workerDomains = workerDomains,
            onWorkerDomains = { workerDomains = it; scheduleSave() },
            cfPlainWs80 = cfPlainWs80,
            onCfPlainWs80 = { cfPlainWs80 = it; scheduleSave() },
            cfWs80Wifi = cfWs80Wifi,
            onCfWs80Wifi = { enabled ->
                if (enabled && !savedCfWs80WifiConsented) {
                    confirmWifiWs80Consent = true
                } else {
                    cfWs80Wifi = enabled
                    scheduleSave()
                }
            },
            cfH2Media = cfH2Media,
            onCfH2Media = { cfH2Media = it; scheduleSave() },
            openWs80RequestId = openWs80RequestId
        )
        var technical by rememberSaveable { mutableStateOf(false) }
        AppSectionCard(contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp)) {
            SettingsDisclosure(R.string.settings_advanced, R.string.settings_advanced_hint, technical) {
                technical = !technical
            }
        }
        if (technical) {
            AppSectionCard {
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Icon(Icons.Default.Public, contentDescription = null, tint = MaterialTheme.colorScheme.primary, modifier = Modifier.size(20.dp))
                        Text(
                            stringResource(com.amurcanov.tgwsproxy.R.string.connection),
                            style = MaterialTheme.typography.titleSmall,
                            color = MaterialTheme.colorScheme.primary,
                            fontWeight = FontWeight.SemiBold
                        )
                    }
                    TgwsField(
                        value = bindIpText,
                        onValueChange = { value ->
                            bindIpText = value.trim()
                            if (isLocalBind(bindIpText)) {
                                acceptedBindIp = bindIpText
                                scheduleSave()
                            }
                        },
                        label = stringResource(R.string.local_address_label),
                        isError = !validBindIp(bindIpText),
                        hint = when {
                            !validBindIp(bindIpText) -> stringResource(R.string.invalid_bind_ip)
                            !isLocalBind(bindIpText) -> stringResource(R.string.external_bind_warning)
                            else -> null
                        },
                        enabled = !isRunning && !starting,
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Next)
                    )
                    if (validBindIp(bindIpText) && !isLocalBind(bindIpText) && bindIpText != acceptedBindIp) {
                        TextButton(enabled = !isRunning && !starting, onClick = {
                            acceptedBindIp = bindIpText
                            scheduleSave()
                        }) { Text(stringResource(R.string.confirm_external_bind, bindIpText)) }
                    }
                    TgwsField(
                        value = portText,
                        onValueChange = { value ->
                            val filtered = value.filter(Char::isDigit)
                            if (filtered.length <= 5) {
                                portText = filtered
                                scheduleSave()
                            }
                        },
                        label = stringResource(R.string.port),
                        enabled = !isRunning && !starting,
                        isError = parseProxyPort(portText) == null,
                        hint = if (parseProxyPort(portText) == null) stringResource(R.string.invalid_port) else null,
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number, imeAction = ImeAction.Done)
                    )
                    if (routeMode == RouteMode.MANUAL) OutlinedButton(
                        onClick = { showIpSetupDialog = true },
                        enabled = !cfEnabled && !isRunning,
                        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                        shape = RoundedCornerShape(24.dp),
                        colors = ButtonDefaults.outlinedButtonColors(
                            containerColor = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.5f),
                            disabledContainerColor = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.3f),
                            contentColor = MaterialTheme.colorScheme.primary,
                            disabledContentColor = MaterialTheme.colorScheme.onSurface.copy(alpha = 0.4f)
                        ),
                        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline.copy(alpha = if (cfEnabled || isRunning) 0.2f else 0.5f))
                    ) {
                        Icon(Icons.Default.Settings, null, Modifier.size(20.dp))
                        if (cfEnabled) {
                            Spacer(Modifier.width(8.dp))
                            Text(stringResource(com.amurcanov.tgwsproxy.R.string.auto_cf_enabled), fontWeight = FontWeight.SemiBold)
                        } else {
                            Spacer(Modifier.width(8.dp))
                            Text(stringResource(com.amurcanov.tgwsproxy.R.string.configure_dc_addresses), fontWeight = FontWeight.SemiBold)
                        }
                    }
                }

            }
            AppSectionCard {
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Icon(Icons.Default.Layers, contentDescription = null, tint = MaterialTheme.colorScheme.primary, modifier = Modifier.size(20.dp))
                        Text(
                            stringResource(com.amurcanov.tgwsproxy.R.string.ws_pool),
                            style = MaterialTheme.typography.titleSmall,
                            color = MaterialTheme.colorScheme.primary,
                            fontWeight = FontWeight.SemiBold
                        )
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        val poolOptions = listOf(2, 4, 6)
                        poolOptions.forEach { size ->
                            PoolChip(
                                label = "$size",
                                selected = selectedPoolSize == size,
                                enabled = !isRunning,
                                modifier = Modifier.weight(1f)
                            ) {
                                selectedPoolSize = size
                                scheduleSave()
                            }
                        }
                    }
                    Text(stringResource(R.string.settings_buffer), style = MaterialTheme.typography.titleSmall)
                    Text(
                        stringResource(R.string.settings_buffer_help),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant
                    )
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), modifier = Modifier.fillMaxWidth()) {
                        listOf(128, 256, 512).forEach { size ->
                            PoolChip(
                                label = stringResource(R.string.settings_buffer_option, size),
                                selected = selectedBufferKb == size,
                                enabled = !isRunning,
                                modifier = Modifier.weight(1f)
                            ) { selectedBufferKb = size; scheduleSave() }
                        }
                    }
                }

            }
            AppSectionCard {
                Column(
                    modifier = Modifier.fillMaxWidth(),
                    verticalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    TgwsField(
                        value = savedSecretKey,
                        onValueChange = {},
                        label = stringResource(R.string.secret_key),
                        secret = true,
                        readOnly = true,
                        trailingIcon = {
                            IconButton(
                                onClick = { confirmKeyReplacement = true },
                                enabled = !isRunning && !starting
                            ) {
                                Icon(Icons.Default.Refresh, stringResource(R.string.regenerate_secret))
                            }
                        }
                    )
                }

            }
        }
        AppSectionCard(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(stringResource(R.string.settings_notification), style = MaterialTheme.typography.titleMedium)
            Text(
                stringResource(R.string.settings_notification_description),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant
            )
            TextButton(onClick = {
                val intent = if (android.os.Build.VERSION.SDK_INT >= 26) {
                    Intent(android.provider.Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                        .putExtra(android.provider.Settings.EXTRA_APP_PACKAGE, context.packageName)
                } else {
                    Intent(android.provider.Settings.ACTION_APPLICATION_DETAILS_SETTINGS, "package:${context.packageName}".toUri())
                }
                try {
                    context.startActivity(intent)
                } catch (_: ActivityNotFoundException) {
                    Toast.makeText(context, R.string.settings_notification_unavailable, Toast.LENGTH_SHORT).show()
                }
            }) { Text(stringResource(R.string.settings_notification_system)) }
        }

        AppSectionCard {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Row(
                    modifier = Modifier.weight(1f),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Icon(
                        Icons.Default.PowerSettingsNew, null,
                        tint = MaterialTheme.colorScheme.primary,
                        modifier = Modifier.size(20.dp)
                    )
                    Text(
                        stringResource(com.amurcanov.tgwsproxy.R.string.autostart),
                        style = MaterialTheme.typography.titleSmall,
                        color = MaterialTheme.colorScheme.primary,
                        fontWeight = FontWeight.SemiBold
                    )
                }
                Switch(
                    checked = autoStartOnBoot,
                    onCheckedChange = { enabled ->
                        LifecyclePreferences.setAutoStartOnBoot(context, enabled)
                    }
                )
            }
            Text(stringResource(R.string.autostart_details), style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant)
            if (autoStartOnBoot) BootStartStatus()
        }
        AppSectionCard {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically
            ) {
                Column(modifier = Modifier.weight(1f).padding(end = 12.dp)) {
                    Text(
                        stringResource(R.string.settings_developer_mode),
                        style = MaterialTheme.typography.titleSmall,
                        color = MaterialTheme.colorScheme.primary,
                        fontWeight = FontWeight.SemiBold
                    )
                    Text(
                        stringResource(R.string.settings_developer_mode_help),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant
                    )
                }
                Switch(
                    checked = developerMode,
                    onCheckedChange = { enabled ->
                        LifecyclePreferences.setDeveloperMode(context, enabled)
                    }
                )
            }
        }

        if (developerMode) BuildCallsDiagnostics()
        Spacer(Modifier.height(12.dp))
    }
}

@Composable
private fun RouteModeCard(mode: RouteMode, running: Boolean, change: (RouteMode) -> Unit) {
    var expanded by rememberSaveable { mutableStateOf(false) }
    AppSectionCard(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        SettingsDisclosure(R.string.route_mode, mode.label, expanded) { expanded = !expanded }
        if (expanded) {
            Column(Modifier.selectableGroup()) {
                for (choice in RouteMode.entries) {
                    val checked = choice == mode
                    Row(
                        Modifier.fillMaxWidth()
                            .selectable(
                                selected = checked, role = Role.RadioButton, enabled = !running,
                                onClick = { if (!checked) change(choice) }
                            )
                            .padding(vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        RadioButton(checked, onClick = null, enabled = !running)
                        Column(Modifier.weight(1f).padding(start = 12.dp)) {
                            Text(stringResource(choice.label), style = MaterialTheme.typography.titleSmall)
                            Text(
                                stringResource(choice.description),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant
                            )
                        }
                    }
                }
            }
            if (running) Text(
                stringResource(R.string.route_stop_to_change),
                style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.primary
            )
        } else {
            Text(
                stringResource(mode.description), modifier = Modifier.padding(horizontal = 4.dp),
                style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant
            )
        }
    }
}

@Composable
private fun SettingsDisclosure(title: Int, hint: Int, expanded: Boolean, toggle: () -> Unit) {
    TextButton(onClick = toggle, modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)) {
        Icon(Icons.Default.Settings, null, Modifier.size(20.dp))
        Spacer(Modifier.width(10.dp))
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Text(stringResource(title), style = MaterialTheme.typography.titleMedium)
            Text(stringResource(hint), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
        Icon(if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore, contentDescription = null)
    }
}

@Composable
private fun AdvancedRouteCard(
    running: Boolean,
    cfEnabled: Boolean,
    onCfEnabled: (Boolean) -> Unit,
    customEnabled: Boolean,
    onCustomEnabled: (Boolean) -> Unit,
    customDomain: String,
    onCustomDomain: (String) -> Unit,
    workerDomains: String,
    onWorkerDomains: (String) -> Unit,
    cfPlainWs80: Boolean,
    onCfPlainWs80: (Boolean) -> Unit,
    cfWs80Wifi: Boolean,
    onCfWs80Wifi: (Boolean) -> Unit,
    cfH2Media: Boolean,
    onCfH2Media: (Boolean) -> Unit,
    openWs80RequestId: Int = 0,
) {
    var expanded by rememberSaveable { mutableStateOf(false) }
    LaunchedEffect(openWs80RequestId) {
        if (openWs80RequestId > 0) {
            expanded = true
        }
    }
    val customValid = DomainList.normalize(customDomain).any { it.length <= 246 }
    val workerRejected = workerDomains.isNotBlank() && DomainList.normalize(workerDomains).isEmpty()
    AppSectionCard(contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp)) {
        Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
            SettingsDisclosure(R.string.settings_routes, R.string.settings_routes_hint, expanded) {
                expanded = !expanded
            }
            if (expanded) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Icon(Icons.Default.Cloud, null, tint = MaterialTheme.colorScheme.primary, modifier = Modifier.size(20.dp))
                    Text(stringResource(R.string.settings_cloudflare), Modifier.weight(1f), style = MaterialTheme.typography.titleSmall)
                    Switch(checked = cfEnabled, onCheckedChange = onCfEnabled, enabled = !running)
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) {
                        Text(stringResource(R.string.settings_cf_ws80), style = MaterialTheme.typography.titleSmall)
                        Text(
                            stringResource(R.string.settings_cf_ws80_warning),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.error
                        )
                    }
                    Switch(
                        checked = cfPlainWs80,
                        onCheckedChange = onCfPlainWs80,
                        enabled = !running && cfEnabled
                    )
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) {
                        Text(stringResource(R.string.settings_cf_ws80_wifi), style = MaterialTheme.typography.titleSmall)
                        Text(
                            stringResource(R.string.settings_cf_ws80_wifi_desc),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.error
                        )
                    }
                    Switch(
                        checked = cfWs80Wifi,
                        onCheckedChange = onCfWs80Wifi,
                        enabled = !running && (cfEnabled || workerDomains.isNotBlank() || cfWs80Wifi)
                    )
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) {
                        Text(stringResource(R.string.settings_cf_h2_media), style = MaterialTheme.typography.titleSmall)
                        Text(
                            stringResource(R.string.settings_cf_h2_media_desc),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                    Switch(
                        checked = cfH2Media,
                        onCheckedChange = onCfH2Media,
                        enabled = !running && cfEnabled
                    )
                }
                if (running) {
                    val context = LocalContext.current
                    OutlinedButton(
                        onClick = { com.amurcanov.tgwsproxy.ProxyController.stop(context) },
                        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                        shape = RoundedCornerShape(12.dp)
                    ) {
                        Text(stringResource(R.string.settings_stop_proxy_to_change))
                    }
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) {
                        Text(stringResource(R.string.settings_custom_cf), style = MaterialTheme.typography.titleSmall)
                        Text(
                            stringResource(R.string.settings_custom_cf_help),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant
                        )
                    }
                    Switch(
                        checked = customEnabled,
                        onCheckedChange = { enabled ->
                            if (!enabled || customValid) onCustomEnabled(enabled)
                        },
                        enabled = !running && cfEnabled && (!customEnabled && customValid || customEnabled)
                    )
                }
                TgwsField(
                    value = customDomain, onValueChange = onCustomDomain, enabled = !running && cfEnabled,
                    label = stringResource(R.string.settings_custom_cf),
                    isError = customDomain.isNotBlank() && !customValid,
                    hint = if (customDomain.isNotBlank() && !customValid) stringResource(R.string.settings_domains_invalid) else null,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Next)
                )
                TgwsField(
                    value = workerDomains, onValueChange = onWorkerDomains, enabled = !running,
                    label = stringResource(R.string.settings_worker_domains),
                    hint = stringResource(if (workerRejected) R.string.settings_domains_invalid else R.string.settings_worker_help),
                    isError = workerRejected,
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Done)
                )
            }
        }
    }
}

@Composable
private fun PoolChip(
    label: String,
    selected: Boolean,
    enabled: Boolean = true,
    modifier: Modifier = Modifier,
    onClick: () -> Unit
) {
    Button(
        onClick = onClick,
        enabled = enabled,
        shape = RoundedCornerShape(24.dp),
        modifier = modifier.heightIn(min = 48.dp),
        contentPadding = PaddingValues(horizontal = 6.dp, vertical = 8.dp),
        colors = ButtonDefaults.buttonColors(
            containerColor = if (selected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.surfaceVariant,
            contentColor = if (selected) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurface
        )
    ) {
        Text(
            label,
            fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium
        )
    }
}


@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun IpSetupDialog(
    isExperimental: Boolean,
    onExperimentalChange: (Boolean) -> Unit,
    dc1Text: String, onDc1Change: (String) -> Unit,
    dc2Text: String, onDc2Change: (String) -> Unit,
    dc3Text: String, onDc3Change: (String) -> Unit,
    dc4Text: String, onDc4Change: (String) -> Unit,
    dc5Text: String, onDc5Change: (String) -> Unit,
    dc203Text: String, onDc203Change: (String) -> Unit,
    dc1mText: String, onDc1mChange: (String) -> Unit,
    dc2mText: String, onDc2mChange: (String) -> Unit,
    dc3mText: String, onDc3mChange: (String) -> Unit,
    dc4mText: String, onDc4mChange: (String) -> Unit,
    dc5mText: String, onDc5mChange: (String) -> Unit,
    dc203mText: String, onDc203mChange: (String) -> Unit,
    onDismiss: () -> Unit
) {
    val onIpChange = { newValue: String, update: (String) -> Unit ->
        update(newValue.filter { it.isDigit() || it == '.' })
    }

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false)
    ) {
        Surface(
            shape = RoundedCornerShape(24.dp),
            color = MaterialTheme.colorScheme.surface,
            tonalElevation = 8.dp,
            modifier = Modifier
                .fillMaxWidth(0.95f)
                .wrapContentHeight()
                .heightIn(max = 560.dp)
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(24.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp)
            ) {
                Text(
                    stringResource(com.amurcanov.tgwsproxy.R.string.dc_addresses),
                    style = MaterialTheme.typography.titleLarge,
                    fontWeight = FontWeight.Bold
                )

                @Composable
                fun dcInput(label: String, value: String, update: (String) -> Unit) {
                    TgwsField(
                        value = value, label = label,
                        onValueChange = { onIpChange(it, update) },
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Next)
                    )
                }

                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .weight(1f, fill = false)
                        .verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(12.dp)
                ) {
                    if (BuildConfig.DEBUG && isExperimental) {
                        dcInput("DC1", dc1Text, onDc1Change)
                        dcInput("DC2", dc2Text, onDc2Change)
                        dcInput("DC3", dc3Text, onDc3Change)
                        dcInput("DC4", dc4Text, onDc4Change)
                        dcInput("DC5", dc5Text, onDc5Change)
                        dcInput("DC203", dc203Text, onDc203Change)

                        HorizontalDivider(modifier = Modifier.padding(vertical = 4.dp))

                        Text(stringResource(com.amurcanov.tgwsproxy.R.string.media_dcs), style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.Bold)

                        dcInput("DC1m", dc1mText, onDc1mChange)
                        dcInput("DC2m", dc2mText, onDc2mChange)
                        dcInput("DC3m", dc3mText, onDc3mChange)
                        dcInput("DC4m", dc4mText, onDc4mChange)
                        dcInput("DC5m", dc5mText, onDc5mChange)
                        dcInput("DC203m", dc203mText, onDc203mChange)
                    } else {
                        dcInput("DC2", dc2Text, onDc2Change)
                        dcInput("DC4", dc4Text, onDc4Change)
                    }
                }

                if (BuildConfig.DEBUG) Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        stringResource(com.amurcanov.tgwsproxy.R.string.experimental_mode),
                        style = MaterialTheme.typography.bodyMedium,
                        fontWeight = FontWeight.SemiBold
                    )
                    Switch(
                        checked = isExperimental,
                        onCheckedChange = onExperimentalChange
                    )
                }

                Button(
                    onClick = onDismiss,
                    modifier = Modifier.fillMaxWidth().height(48.dp),
                    shape = RoundedCornerShape(24.dp)
                ) {
                    Text(stringResource(com.amurcanov.tgwsproxy.R.string.done), fontWeight = FontWeight.SemiBold)
                }
            }
        }
    }
}
