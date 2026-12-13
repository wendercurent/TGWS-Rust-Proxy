package com.amurcanov.tgwsproxy

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.provider.Settings
import android.text.format.Formatter
import android.util.Log
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlin.time.Duration.Companion.milliseconds
import java.util.concurrent.Executors

class ProxyService : Service() {

    private val connectivity by lazy { getSystemService(CONNECTIVITY_SERVICE) as ConnectivityManager }
    private var lastNetworkSnapshot: NetworkSnapshot? = null
    private var observesDefaultNetwork = false
    private var observesLegacyNetwork = false
    private var observesLegacyNetworkProperties = false
    private val networkHandler = Handler(Looper.getMainLooper())
    private val networkSnapshot = Runnable { reportDefaultNetwork() }
    private val legacyNetworkReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            scheduleImmediateNetworkSnapshot()
        }
    }
    private val bootCount by lazy {
        runCatching { Settings.Global.getInt(contentResolver, "boot_count", -1) }.getOrDefault(-1)
    }
    private val defaultNetworkCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            val observedDefault = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) network.networkHandle else null
            scheduleImmediateNetworkSnapshot(observedDefault)
        }
        override fun onLost(network: Network) = scheduleImmediateNetworkSnapshot()
        override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) =
            scheduleNetworkSnapshot()

        override fun onLinkPropertiesChanged(network: Network, linkProperties: LinkProperties) =
            scheduleNetworkSnapshot()
    }

    private var wakeLock: PowerManager.WakeLock? = null
    private var statsJob: Job? = null
    private var restartJob: Job? = null
    private var lastNotificationContent: String = ""
    private var lastNotificationDetails: String? = null
    private var inForeground = false
    private var bootAttempt = false
    private var sessionStartedAtMs: Long = 0L
    @Volatile
    private var stopInProgress = false
    @Volatile
    private var destroyed = false
    @Volatile
    private var lifecycleGeneration = 0L
    private val serviceScope = CoroutineScope(Dispatchers.IO + SupervisorJob())
    private val nativeStopCoordinator = NativeStopCoordinator(
        executor = nativeExecutor,
        stopAction = { NativeProxy.stopProxy() },
        isStoppedCheck = { NativeProxy.connectionState() == ProxyConnectionState.STOPPED },
        timeout = NATIVE_STOP_WAIT_MS.milliseconds,
        onFailure = { reason, error ->
            if (error is LinkageError) {
                Log.w(TAG, "Native proxy library unavailable during $reason", error)
            } else {
                Log.w(TAG, "StopProxy failed during $reason", error)
            }
        },
        onTimeout = { reason, timeoutMs ->
            Log.w(TAG, "Native stop is still running after ${timeoutMs}ms during $reason")
        },
    )

    // Saved intent extras for restart on kill / onTaskRemoved
    private var lastBindIp: String = "127.0.0.1"
    private var lastPort: Int = BuildConfig.DEFAULT_PROXY_PORT
    private var lastIps: String = ""
    private var lastPoolSize: Int = 4
    private var lastBufferKb: Int = 256
    private var lastCfPlainWs80: Boolean = false
    private var lastCfWs80Wifi: Boolean = false
    private var lastCfH2Media: Boolean = false
    private var lastWorkerDomains: String = ""
    private var lastCfEnabled: Boolean = true
    private var lastCfPriority: Boolean = true
    private var lastCfDomain: String = ""
    private var lastSecretKey: String = ""

    companion object {
        const val ACTION_START = "com.amurcanov.tgwsproxy.START"
        const val ACTION_STOP = "com.amurcanov.tgwsproxy.STOP"
        const val ACTION_RESTART = "com.amurcanov.tgwsproxy.RESTART"
        const val EXTRA_FROM_BOOT = "EXTRA_FROM_BOOT"
        const val EXTRA_BIND_IP = "EXTRA_BIND_IP"
        const val EXTRA_PORT = "EXTRA_PORT"
        const val EXTRA_IPS = "EXTRA_IPS"
        const val EXTRA_POOL_SIZE = "EXTRA_POOL_SIZE"
        const val EXTRA_BUFFER_KB = "EXTRA_BUFFER_KB"
        const val EXTRA_CF_PLAIN_WS80 = "EXTRA_CF_PLAIN_WS80"
        const val EXTRA_CF_WS80_WIFI = "EXTRA_CF_WS80_WIFI"
        const val EXTRA_CF_H2_MEDIA = "EXTRA_CF_H2_MEDIA"
        const val EXTRA_WORKER_DOMAINS = "EXTRA_WORKER_DOMAINS"
        const val EXTRA_CFPROXY_ENABLED = "EXTRA_CFPROXY_ENABLED"
        const val EXTRA_CFPROXY_PRIORITY = "EXTRA_CFPROXY_PRIORITY"
        const val EXTRA_CFPROXY_DOMAIN = "EXTRA_CFPROXY_DOMAIN"
        const val EXTRA_SECRET_KEY = "EXTRA_SECRET_KEY"
        const val EXTRA_OPEN_WS80_SETTINGS = "EXTRA_OPEN_WS80_SETTINGS"
        
        private const val NOTIFICATION_ID = 101
        private const val WS80_SUGGESTION_NOTIFICATION_ID = 102
        private const val CHANNEL_ID = "TG_WS_Proxy_Service_v4"
        private const val SUGGESTION_CHANNEL_ID = "TG_WS_Proxy_Suggestions_v1"
        private const val TAG = "ProxyService"

        // Wakelock refresh interval (25 min, re-acquire before 30-min timeout)
        private const val WAKELOCK_TIMEOUT_MS = 30L * 60 * 1000
        private const val WAKELOCK_REFRESH_MS = 25L * 60 * 1000

        // Stats/notification update interval
        private const val STATS_UPDATE_MS = 3_000L
        private const val OUTAGE_CONFIRMATION_MS = 9_000L
        private const val NATIVE_STOP_WAIT_MS = 3_000L
        private const val NETWORK_SNAPSHOT_DELAY_MS = 250L
        // Serialize native configuration/start/stop across service recreations.
        private val nativeExecutor = Executors.newSingleThreadExecutor { task ->
            Thread(task, "ProxyNative").apply { isDaemon = true }
        }

        private val _isRunning = MutableStateFlow(false)
        val isRunning: StateFlow<Boolean> = _isRunning
        private val _activeProxyLink = MutableStateFlow<String?>(null)
        internal val activeProxyLink: StateFlow<String?> = _activeProxyLink
        private val _connectionState = MutableStateFlow(ProxyConnectionState.STOPPED)
        val connectionState: StateFlow<ProxyConnectionState> = _connectionState
        private val _startupInProgress = MutableStateFlow(false)
        val startupInProgress: StateFlow<Boolean> = _startupInProgress
        private val _startupError = MutableStateFlow<String?>(null)
        val startupError: StateFlow<String?> = _startupError
        private val _sessionTraffic = MutableStateFlow<ProxySessionTraffic?>(null)
        internal val sessionTraffic: StateFlow<ProxySessionTraffic?> = _sessionTraffic
        private val _networkAvailable = MutableStateFlow(true)
        val networkAvailable: StateFlow<Boolean> = _networkAvailable
        private val _ws80SuggestionActive = MutableStateFlow(false)
        val ws80SuggestionActive: StateFlow<Boolean> = _ws80SuggestionActive
        private val _ws80SuggestionTarget = MutableStateFlow(Ws80SuggestionTarget.NONE)
        internal val ws80SuggestionTarget: StateFlow<Ws80SuggestionTarget> = _ws80SuggestionTarget
        @Volatile
        private var ws80LastGeneration: Long = 0L
        @Volatile
        private var ws80AcknowledgedGeneration: Long = 0L

        fun clearWs80Suggestion(context: android.content.Context, acknowledgeCurrentOutage: Boolean = true) {
            if (acknowledgeCurrentOutage && ws80LastGeneration > 0L) {
                ws80AcknowledgedGeneration = ws80LastGeneration
            }
            _ws80SuggestionTarget.value = Ws80SuggestionTarget.NONE
            _ws80SuggestionActive.value = false
            val manager = context.getSystemService(NOTIFICATION_SERVICE) as? NotificationManager
            manager?.cancel(WS80_SUGGESTION_NOTIFICATION_ID)
        }
    }

    override fun onCreate() {
        super.onCreate()
        LogManager.attach(applicationContext)
        createNotificationChannel()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            try {
                connectivity.registerDefaultNetworkCallback(defaultNetworkCallback)
                observesDefaultNetwork = true
            } catch (e: RuntimeException) {
                Log.w(TAG, "Default-network observer unavailable", e)
            }
        } else {
            @Suppress("DEPRECATION")
            registerReceiver(legacyNetworkReceiver, IntentFilter(ConnectivityManager.CONNECTIVITY_ACTION))
            observesLegacyNetwork = true
            try {
                // This callback includes non-default networks; each event only triggers a fresh
                // sample of the platform default. The broadcast also reports default switches
                // between networks that are already available to this callback.
                val request = NetworkRequest.Builder()
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                    .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                    .build()
                connectivity.registerNetworkCallback(request, defaultNetworkCallback)
                observesLegacyNetworkProperties = true
            } catch (e: RuntimeException) {
                Log.w(TAG, "Network property observer unavailable", e)
            }
        }
    }

    private fun scheduleNetworkSnapshot() {
        if (destroyed) return
        networkHandler.removeCallbacks(networkSnapshot)
        networkHandler.postDelayed(networkSnapshot, NETWORK_SNAPSHOT_DELAY_MS)
    }

    private fun scheduleImmediateNetworkSnapshot(observedDefault: Long? = null) {
        if (destroyed) return
        networkHandler.removeCallbacks(networkSnapshot)
        networkHandler.post { reportDefaultNetwork(observedDefault) }
    }

    @Suppress("DEPRECATION")
    private fun reportDefaultNetwork(observedDefault: Long? = null) {
        if (destroyed || !inForeground) return
        val modernNetworkHandle = Build.VERSION.SDK_INT >= Build.VERSION_CODES.M
        val legacyInfo = if (modernNetworkHandle) null else connectivity.activeNetworkInfo?.takeIf { it.isConnected }
        val active = if (modernNetworkHandle) {
            connectivity.activeNetwork
        } else {
            legacyInfo?.let { info ->
                connectivity.allNetworks.singleOrNull { network ->
                    connectivity.getNetworkInfo(network)?.let { it.type == info.type && it.isConnected } == true
                }
            }
        }
        val capabilities = active?.let(connectivity::getNetworkCapabilities)
        val transport = when {
            active == null && legacyInfo == null -> 0
            capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true ||
                legacyInfo?.type == ConnectivityManager.TYPE_VPN -> 4
            capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true ||
                legacyInfo?.type == ConnectivityManager.TYPE_WIFI -> 1
            capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) == true ||
                legacyInfo?.type == ConnectivityManager.TYPE_MOBILE -> 2
            else -> 3
        }
        val validated = Build.VERSION.SDK_INT >= Build.VERSION_CODES.M &&
            capabilities?.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) == true
        val hasInternet = capabilities?.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            ?: (legacyInfo != null)
        val links = active?.let(connectivity::getLinkProperties)?.let {
            NetworkSnapshotPolicy.normalizeLinks(
                linkAddresses = it.linkAddresses.map { address -> address.toString() },
                dnsServers = it.dnsServers.map { address -> address.hostAddress.orEmpty() },
            )
        }
        val snapshot = NetworkSnapshot(
            networkHandle = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                active?.networkHandle
            } else {
                NetworkSnapshotPolicy.legacyNetworkHandle(active?.hashCode(), legacyInfo?.type)
            },
            transport = transport,
            validated = validated,
            hasInternet = hasInternet,
            links = links,
        )
        _networkAvailable.value = NetworkSnapshotPolicy.isNetworkAvailable(snapshot)
        val transition = NetworkSnapshotPolicy.evaluate(lastNetworkSnapshot, snapshot, observedDefault)
        lastNetworkSnapshot = snapshot
        if (transition is NetworkTransition.Notify) {
            val identity = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M &&
                active != null && bootCount >= 0 && transition.transport in 1..2
            ) {
                active.networkHandle xor (bootCount.toLong() shl 17)
            } else 0L
            try {
                NativeProxy.notifyDefaultNetwork(transition.transport, identity, transition.replaced)
            } catch (_: LinkageError) {
                // startProxy reports the missing library through the startup error path.
                Log.w(TAG, "Network notification unavailable")
            }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_START -> {
                val fromBoot = intent.getBooleanExtra(EXTRA_FROM_BOOT, false)
                if (fromBoot) {
                    if (_isRunning.value || _startupInProgress.value || stopInProgress) {
                        BootHistory.complete(this, BootOutcome.ALREADY_RUNNING)
                        return if (stopInProgress) START_NOT_STICKY else START_REDELIVER_INTENT
                    }
                    val result = BootHistory.status(this)
                    if (result == BootOutcome.USER_STOPPED ||
                        (flags and START_FLAG_REDELIVERY == 0 && result != BootOutcome.REQUESTED)
                    ) {
                        stopSelfResult(startId)
                        return START_NOT_STICKY
                    }
                    bootAttempt = result == BootOutcome.REQUESTED
                }
                val bindIp = intent.getStringExtra(EXTRA_BIND_IP) ?: "127.0.0.1"
                val port = intent.getIntExtra(EXTRA_PORT, BuildConfig.DEFAULT_PROXY_PORT)
                val ips = intent.getStringExtra(EXTRA_IPS) ?: ""
                val poolSize = intent.getIntExtra(EXTRA_POOL_SIZE, 4)
                val bufferKb = intent.getIntExtra(EXTRA_BUFFER_KB, 256)
                val cfPlainWs80 = intent.getBooleanExtra(EXTRA_CF_PLAIN_WS80, false)
                val cfWs80Wifi = intent.getBooleanExtra(EXTRA_CF_WS80_WIFI, false)
                val cfH2Media = intent.getBooleanExtra(EXTRA_CF_H2_MEDIA, false)
                val workerDomains = intent.getStringExtra(EXTRA_WORKER_DOMAINS) ?: ""
                val cfEnabled = intent.getBooleanExtra(EXTRA_CFPROXY_ENABLED, true)
                val cfPriority = intent.getBooleanExtra(EXTRA_CFPROXY_PRIORITY, true)
                val cfDomain = intent.getStringExtra(EXTRA_CFPROXY_DOMAIN) ?: ""
                val secretKey = intent.getStringExtra(EXTRA_SECRET_KEY) ?: ""
                startProxy(bindIp, port, ips, poolSize, cfEnabled, cfPriority, cfDomain, secretKey, bufferKb, workerDomains, cfPlainWs80, cfWs80Wifi, cfH2Media)
            }
            ACTION_STOP -> {
                BootHistory.stopped(this)
                bootAttempt = false
                stopProxy()
                return START_NOT_STICKY
            }
            ACTION_RESTART -> {
                restartProxy()
            }
            else -> {
                if (!_isRunning.value && !_startupInProgress.value) stopSelfResult(startId)
                return START_NOT_STICKY
            }
        }
        // Process death can redeliver the configuration. Explicit stop is not sticky.
        return if (inForeground) START_REDELIVER_INTENT else START_NOT_STICKY
    }

    private fun startProxy(bindIp: String, port: Int, ips: String, poolSize: Int = 4,
                           cfEnabled: Boolean = true, cfPriority: Boolean = true,
                           cfDomain: String = "", secretKey: String = "",
                           bufferKb: Int = 256, workerDomains: String = "",
                           cfPlainWs80: Boolean = false,
                           cfWs80Wifi: Boolean = false,
                           cfH2Media: Boolean = false) {
        if (destroyed || _isRunning.value || _startupInProgress.value ||
            stopInProgress || restartJob?.isActive == true) return
        val generation = ++lifecycleGeneration
        _activeProxyLink.value = null
        _sessionTraffic.value = null
        _startupError.value = null
        _startupInProgress.value = true

        // Save params for restart
        lastBindIp = bindIp
        lastPort = port
        lastIps = ips
        lastPoolSize = poolSize
        lastBufferKb = bufferKb
        lastCfPlainWs80 = cfPlainWs80
        lastCfWs80Wifi = cfWs80Wifi
        lastCfH2Media = cfH2Media
        lastWorkerDomains = workerDomains
        lastCfEnabled = cfEnabled
        lastCfPriority = cfPriority
        lastCfDomain = cfDomain
        lastSecretKey = secretKey
        sessionStartedAtMs = SystemClock.elapsedRealtime()
        lastNotificationDetails = null
        lastNotificationContent = getString(R.string.notification_starting)

        try {
            val notification = createNotification(lastNotificationContent)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                startForeground(
                    NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
                )
            } else {
                startForeground(NOTIFICATION_ID, notification)
            }
        } catch (_: RuntimeException) {
            finishBoot(BootOutcome.SYSTEM_DENIED)
            _startupError.value = getString(R.string.foreground_start_denied)
            _startupInProgress.value = false
            LogManager.record(ServiceEvent.FOREGROUND_FAILED)
            stopSelf()
            return
        }
        inForeground = true
        // Do not load JNA or sample the network before the foreground deadline.
        reportDefaultNetwork()
        LogManager.record(if (bootAttempt) ServiceEvent.BOOT_START else ServiceEvent.START)

        acquireWakeLock()
        stopInProgress = false
        
        // Set the native options before the listener starts accepting clients.
        nativeExecutor.execute {
            if (generation != lifecycleGeneration || destroyed) return@execute
            try {
                NativeProxy.setPoolSize(poolSize)
                NativeProxy.setBufferSizeKb(bufferKb)
                NativeProxy.setCfProxyCacheDir(cacheDir.absolutePath)
                NativeProxy.setRouteCacheDir(noBackupFilesDir.absolutePath)
                val routes = runBlocking {
                    // A tile/boot start can already be in flight when the user
                    // selects TLS only. Recheck after the UI startup guard is set.
                    check(LifecyclePreferences.awaitPending())
                    val store = SettingsStore(applicationContext)
                    store.routeMode.first().transportSettings(
                        store.stickyRouting.first(), cfEnabled, cfPriority, cfPlainWs80, cfWs80Wifi, cfH2Media
                    )
                }
                val manual = routes.mode == RouteMode.MANUAL
                NativeProxy.setCfWorkerDomains(if (manual) workerDomains else "")
                NativeProxy.configureTransport(routes, cfDomain)
                val result = NativeProxy.startProxy(
                    bindIp, port, if (manual) ips else "", secretKey, if (BuildConfig.DEBUG) 1 else 0
                )
                if (result == 0) {
                    serviceScope.launch(Dispatchers.Main) {
                        if (generation == lifecycleGeneration && !destroyed) {
                            updateRunningState(true)
                            finishBoot(BootOutcome.LISTENING)
                            LogManager.record(ServiceEvent.LISTENING)
                            _activeProxyLink.value = telegramProxyLink(bindIp, port, secretKey)
                            _connectionState.value = ProxyConnectionState.LISTENING
                            _startupInProgress.value = false
                            updateNotification(getString(R.string.status_listening), force = true)
                            scheduleImmediateNetworkSnapshot()
                            Log.i(TAG, "Proxy ready: listening on port $port")
                        }
                    }
                } else {
                    Log.e(TAG, "StartProxy returned error code: $result")
                    serviceScope.launch(Dispatchers.Main) {
                        if (generation != lifecycleGeneration || destroyed) return@launch
                        finishBoot(if (result == -4) BootOutcome.PORT_IN_USE else BootOutcome.START_FAILED)
                        LogManager.record(ServiceEvent.START_FAILED)
                        val message = if (result == -4) {
                            getString(R.string.port_is_not_available, port).also {
                                Toast.makeText(this@ProxyService, it, Toast.LENGTH_SHORT).show()
                            }
                        } else {
                            getString(R.string.notification_start_error_code, result)
                        }
                        _startupError.value = message
                        _startupInProgress.value = false
                        updateNotification(message, force = true)
                        delay(3000.milliseconds)
                        if (generation == lifecycleGeneration) stopProxy()
                    }
                }
            } catch (e: Throwable) {
                Log.e(TAG, "Failed to start proxy via JNA", e)
                serviceScope.launch(Dispatchers.Main) {
                    if (generation != lifecycleGeneration || destroyed) return@launch
                    finishBoot(BootOutcome.START_FAILED)
                    LogManager.record(ServiceEvent.START_FAILED)
                    val message = getString(R.string.notification_start_failed)
                    _startupError.value = message
                    _startupInProgress.value = false
                    updateNotification(message, force = true)
                    delay(3000.milliseconds)
                    if (generation == lifecycleGeneration) stopProxy()
                }
            }
        }

        // Stats updater. Notification updates are throttled so the system keeps
        // a stable foreground entry instead of constantly reordering it.
        statsJob = serviceScope.launch {
            var outageSince: Long? = null
            // WakeLock refresh sub-job: re-acquire before system timeout
            launch {
                while (isActive) {
                    delay(WAKELOCK_REFRESH_MS.milliseconds)
                    refreshWakeLock()
                }
            }

            while (isActive) {
                delay(STATS_UPDATE_MS.milliseconds)
                if (_isRunning.value && !stopInProgress) {
                    try {
                        val observation = NativeProxy.connectionState()
                        if (!isActive || generation != lifecycleGeneration) return@launch
                        if (observation == ProxyConnectionState.STOPPED) {
                            withContext(Dispatchers.Main) {
                                if (generation == lifecycleGeneration && !stopInProgress) {
                                    _startupError.value = getString(R.string.notification_start_failed)
                                    stopProxy()
                                }
                            }
                            return@launch
                        }
                        val now = SystemClock.elapsedRealtime()
                        val state = if (observation == ProxyConnectionState.NO_AVAILABLE_ROUTE) {
                            val since = outageSince ?: now.also { outageSince = it }
                            if (now - since >= OUTAGE_CONFIRMATION_MS) observation else ProxyConnectionState.CONNECTING
                        } else {
                            outageSince = null
                            observation
                        }
                        val traffic = ProxySessionTraffic.parse(NativeProxy.getStats())
                        val suggestionSnapshot = Ws80SuggestionSnapshot.parse(NativeProxy.routeDiagnostics())
                        if (suggestionSnapshot != null && suggestionSnapshot.generation > 0L) {
                            ws80LastGeneration = suggestionSnapshot.generation
                        }
                        val store = SettingsStore(applicationContext)
                        val savedWs80 = store.cfPlainWs80.first()
                        val savedWs80Wifi = store.cfWs80Wifi.first()
                        val dismissedUntil = store.ws80SuggestionDismissedUntil.first()
                        val neverSuggest = store.ws80SuggestionNever.first()
                        val suggestTarget = Ws80SuggestionPolicy.suggestTarget(
                            isRunning = _isRunning.value && !stopInProgress && store.routeMode.first() == RouteMode.MANUAL,
                            snapshot = suggestionSnapshot,
                            savedCfPlainWs80 = savedWs80,
                            savedCfWs80Wifi = savedWs80Wifi,
                            dismissedUntilMs = dismissedUntil,
                            neverSuggest = neverSuggest,
                            acknowledgedGeneration = ws80AcknowledgedGeneration,
                            nowMs = System.currentTimeMillis(),
                        )
                        withContext(Dispatchers.Main.immediate) {
                            if (generation == lifecycleGeneration && inForeground && !stopInProgress) {
                                _connectionState.value = state
                                traffic?.let { _sessionTraffic.value = it }
                                updateSessionNotification(state)
                                updateWs80SuggestionNotification(suggestTarget)
                            }
                        }
                    } catch (e: Exception) {
                        Log.w(TAG, "Stats update failed", e)
                    }
                }
            }
        }
    }

    private fun updateSessionNotification(state: ProxyConnectionState) {
        val traffic = _sessionTraffic.value
        val status = getString(when (state) {
            ProxyConnectionState.LISTENING -> R.string.notification_waiting_telegram
            ProxyConnectionState.RELAYING_BYTES -> R.string.status_user_connected
            else -> state.label
        })
        val total = traffic?.let { Formatter.formatFileSize(this, it.total) }
        val content = if (total == null) status else getString(R.string.notification_session, status, total)
        val details = if (traffic != null && total != null) {
            getString(
                R.string.notification_session_details,
                status,
                total,
                Formatter.formatFileSize(this, traffic.received),
                Formatter.formatFileSize(this, traffic.sent)
            )
        } else null
        updateNotification(content, details)
    }

    private fun updateNotification(content: String, details: String? = null, force: Boolean = false) {
        if (!force && content == lastNotificationContent && details == lastNotificationDetails) return

        lastNotificationContent = content
        lastNotificationDetails = details
        try {
            val manager = getSystemService(NOTIFICATION_SERVICE) as? NotificationManager
            manager?.notify(NOTIFICATION_ID, createNotification(content, details))
        } catch (e: Exception) {
            Log.w(TAG, "Failed to update notification", e)
        }
    }

    private fun restartProxy() {
        if (stopInProgress || restartJob?.isActive == true) return
        if (lastPort <= 0 || lastSecretKey.isEmpty()) {
            Log.w(TAG, "Restart requested without saved proxy configuration")
            return
        }

        val restartGen = ++lifecycleGeneration
        _startupInProgress.value = false
        restartJob = serviceScope.launch(Dispatchers.Main.immediate) {
            Log.i(TAG, "Restarting proxy from notification")
            updateNotification(getString(R.string.notification_restarting), force = true)

            statsJob?.cancel()
            statsJob = null

            ProxyServiceStopWiring.executeRestart(
                coordinator = nativeStopCoordinator,
                expectedGeneration = restartGen,
                currentGeneration = { lifecycleGeneration },
                isDestroyed = { destroyed },
                onStoppedCleanup = {
                    releaseWakeLock()
                    updateRunningState(false)
                    restartJob = null
                },
                onRestartBlocked = { stopOutcome ->
                    restartJob = null
                    Log.w(TAG, "Skipping proxy restart because native stop outcome was $stopOutcome (listener still active)")
                    if (stopOutcome != NativeStopOutcome.CANCELLED) {
                        _startupError.value = getString(R.string.notification_start_failed)
                        updateNotification(getString(R.string.notification_start_failed), force = true)
                    }
                },
                onStartNewInstance = {
                    startProxy(
                        bindIp = lastBindIp,
                        port = lastPort,
                        ips = lastIps,
                        poolSize = lastPoolSize,
                        cfEnabled = lastCfEnabled,
                        bufferKb = lastBufferKb,
                        cfPlainWs80 = lastCfPlainWs80,
                        cfWs80Wifi = lastCfWs80Wifi,
                        cfH2Media = lastCfH2Media,
                        workerDomains = lastWorkerDomains,
                        cfPriority = lastCfPriority,
                        cfDomain = lastCfDomain,
                        secretKey = lastSecretKey
                    )
                },
            )
        }
    }

    private fun finishBoot(result: BootOutcome) {
        if (bootAttempt) {
            BootHistory.complete(this, result)
            bootAttempt = false
        }
    }

    private fun stopProxy() {
        if (stopInProgress) return
        stopInProgress = true
        ++lifecycleGeneration
        restartJob?.cancel()
        restartJob = null
        statsJob?.cancel()
        statsJob = null
        serviceScope.launch(Dispatchers.Main.immediate) {
            try {
                updateNotification(getString(R.string.notification_stopping), force = true)
                ProxyServiceStopWiring.executeStop(
                    coordinator = nativeStopCoordinator,
                    onConfirmedStopped = {
                        releaseWakeLock()
                        updateRunningState(false)
                        inForeground = false
                        LogManager.record(ServiceEvent.STOPPED)
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                            stopForeground(STOP_FOREGROUND_REMOVE)
                        } else {
                            @Suppress("DEPRECATION")
                            stopForeground(true)
                        }
                        stopSelf()
                    },
                    onStopIncomplete = { stopOutcome ->
                        Log.w(TAG, "Native stop incomplete ($stopOutcome): keeping service alive while listener may still be active")
                        _startupError.value = getString(R.string.notification_start_failed)
                        updateNotification(getString(R.string.notification_stopping), force = true)
                    },
                )
            } finally {
                stopInProgress = false
            }
        }
    }

    private fun queueNativeStop(reason: String): Deferred<NativeStopOutcome> =
        nativeStopCoordinator.queueStop(reason)

    private suspend fun requestNativeStop(reason: String): NativeStopOutcome =
        nativeStopCoordinator.requestStop(reason)

    /**
     * Called when the user swipes the app from recents.
     * Without this, the service would be killed on many OEM Androids.
     */
    override fun onTaskRemoved(rootIntent: Intent?) {
        super.onTaskRemoved(rootIntent)
        if (_isRunning.value) {
            Log.w(TAG, "onTaskRemoved: proxy is running, service stays alive")
            // The service continues because stopWithTask=false in manifest
            // No action needed — the service keeps running.
        }
    }

    private fun acquireWakeLock() {
        try {
            val powerManager = getSystemService(POWER_SERVICE) as PowerManager
            wakeLock = powerManager.newWakeLock(
                PowerManager.PARTIAL_WAKE_LOCK,
                "TgWsProxy::ServiceWakeLock"
            ).apply {
                // Acquire with timeout. System may ignore indefinite wakelocks.
                acquire(WAKELOCK_TIMEOUT_MS)
            }
            Log.d(TAG, "WakeLock acquired (${WAKELOCK_TIMEOUT_MS / 60000}min)")
        } catch (e: Exception) {
            Log.w(TAG, "Failed to acquire WakeLock", e)
        }
    }

    /**
     * Periodically refresh wakelock to prevent system from expiring it.
     */
    private fun refreshWakeLock() {
        try {
            wakeLock?.let {
                if (it.isHeld) {
                    it.release()
                }
            }
            val powerManager = getSystemService(POWER_SERVICE) as PowerManager
            wakeLock = powerManager.newWakeLock(
                PowerManager.PARTIAL_WAKE_LOCK,
                "TgWsProxy::ServiceWakeLock"
            ).apply {
                acquire(WAKELOCK_TIMEOUT_MS)
            }
            Log.d(TAG, "WakeLock refreshed")
        } catch (e: Exception) {
            Log.w(TAG, "Failed to refresh WakeLock", e)
        }
    }

    private fun releaseWakeLock() {
        try {
            wakeLock?.let {
                if (it.isHeld) {
                    it.release()
                }
            }
        } catch (e: Exception) {
            Log.w(TAG, "Failed to release WakeLock", e)
        }
        wakeLock = null
    }

    private fun updateRunningState(isRunning: Boolean) {
        _isRunning.value = isRunning
        if (!isRunning) {
            _sessionTraffic.value = null
            _startupInProgress.value = false
            _activeProxyLink.value = null
            _connectionState.value = ProxyConnectionState.STOPPED
            clearWs80Suggestion(this, acknowledgeCurrentOutage = false)
            ws80AcknowledgedGeneration = 0L
        }
        ProxyTileSync.requestSync(this)
    }

    private fun updateWs80SuggestionNotification(target: Ws80SuggestionTarget) {
        val prevTarget = _ws80SuggestionTarget.value
        val active = target != Ws80SuggestionTarget.NONE
        _ws80SuggestionTarget.value = target
        _ws80SuggestionActive.value = active
        val manager = getSystemService(NOTIFICATION_SERVICE) as? NotificationManager ?: return
        if (!active) {
            if (prevTarget != Ws80SuggestionTarget.NONE) {
                manager.cancel(WS80_SUGGESTION_NOTIFICATION_ID)
            }
            return
        }
        if (target == prevTarget) return
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(this, android.Manifest.permission.POST_NOTIFICATIONS) !=
            android.content.pm.PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        val titleRes = if (target == Ws80SuggestionTarget.WIFI) {
            R.string.ws80_suggest_wifi_title
        } else {
            R.string.ws80_suggest_title
        }
        val messageRes = if (target == Ws80SuggestionTarget.WIFI) {
            R.string.ws80_suggest_wifi_message
        } else {
            R.string.ws80_suggest_message
        }
        try {
            val openIntent = Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
                putExtra(EXTRA_OPEN_WS80_SETTINGS, true)
            }
            val pendingIntent = PendingIntent.getActivity(
                this, 202, openIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
            val notification = NotificationCompat.Builder(this, SUGGESTION_CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_notification_relay)
                .setContentTitle(getString(titleRes))
                .setContentText(getString(messageRes))
                .setStyle(NotificationCompat.BigTextStyle().bigText(getString(messageRes)))
                .setAutoCancel(true)
                .setOnlyAlertOnce(true)
                .setContentIntent(pendingIntent)
                .addAction(0, getString(R.string.ws80_suggest_open_settings), pendingIntent)
                .setPriority(NotificationCompat.PRIORITY_LOW)
                .build()
            manager.notify(WS80_SUGGESTION_NOTIFICATION_ID, notification)
        } catch (e: Exception) {
            Log.w(TAG, "Failed to post WS/80 suggestion notification", e)
        }
    }

    private fun createNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val serviceChannel = NotificationChannel(
                CHANNEL_ID,
                getString(R.string.notification_channel_name),
                NotificationManager.IMPORTANCE_LOW
            ).apply {
                description = getString(R.string.notification_channel_description)
                setShowBadge(false)
                setSound(null, null)
                enableVibration(false)
                enableLights(false)
                lockscreenVisibility = Notification.VISIBILITY_PUBLIC
            }
            val suggestionChannel = NotificationChannel(
                SUGGESTION_CHANNEL_ID,
                getString(R.string.ws80_suggest_channel_name),
                NotificationManager.IMPORTANCE_LOW
            ).apply {
                setShowBadge(false)
                setSound(null, null)
                enableVibration(false)
            }
            val manager = getSystemService(NOTIFICATION_SERVICE) as? NotificationManager
            manager?.createNotificationChannel(serviceChannel)
            manager?.createNotificationChannel(suggestionChannel)
        }
    }

    private fun createNotification(content: String, details: String? = null): Notification {
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val openPendingIntent = PendingIntent.getActivity(
            this, 1, openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val stopIntent = Intent(this, ProxyService::class.java).apply {
            action = ACTION_STOP
        }
        val stopPendingIntent = PendingIntent.getService(
            this, 0, stopIntent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val elapsed = (SystemClock.elapsedRealtime() - sessionStartedAtMs).coerceAtLeast(0L)
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(content)
            .apply { details?.let { setStyle(NotificationCompat.BigTextStyle().bigText(it)) } }
            .setSmallIcon(R.drawable.ic_notification_relay)
            .setContentIntent(openPendingIntent) // Tap notification → open app
            .addAction(android.R.drawable.ic_menu_view, getString(R.string.notification_open_app), openPendingIntent)
            .addAction(android.R.drawable.ic_menu_close_clear_cancel, getString(R.string.notification_disconnect), stopPendingIntent)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            // System UI ticks the clock even when the traffic totals are unchanged.
            .setWhen(System.currentTimeMillis() - elapsed)
            .setShowWhen(true)
            .setUsesChronometer(true)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .build()
    }

    override fun onDestroy() {
        destroyed = true
        ++lifecycleGeneration
        if (observesDefaultNetwork || observesLegacyNetworkProperties) {
            connectivity.unregisterNetworkCallback(defaultNetworkCallback)
            observesDefaultNetwork = false
            observesLegacyNetworkProperties = false
        }
        if (observesLegacyNetwork) {
            unregisterReceiver(legacyNetworkReceiver)
            observesLegacyNetwork = false
        }
        networkHandler.removeCallbacksAndMessages(null)
        restartJob?.cancel()
        restartJob = null
        statsJob?.cancel()
        statsJob = null
        releaseWakeLock()
        if (nativeStopCoordinator.isStoppedConfirmed()) {
            updateRunningState(false)
        } else {
            val stopDeferred = queueNativeStop("destroy")
            stopDeferred.invokeOnCompletion {
                if (stopDeferred.isCompleted && !stopDeferred.isCancelled) {
                    val outcome = runCatching { stopDeferred.getCompleted() }.getOrNull()
                    if (outcome?.isCleanStop == true || nativeStopCoordinator.isStoppedConfirmed()) {
                        updateRunningState(false)
                    }
                }
            }
        }
        serviceScope.cancel()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? {
        return null
    }
}
