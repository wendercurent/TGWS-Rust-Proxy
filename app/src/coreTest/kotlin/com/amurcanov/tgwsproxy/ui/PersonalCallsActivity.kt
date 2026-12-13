package com.amurcanov.tgwsproxy.ui

import androidx.annotation.RequiresApi
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.graphics.drawable.ColorDrawable
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalContext
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.VpnService
import android.os.Build
import android.os.Bundle
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import dev.wendercurent.tgws.turndiag.CallTrialProfile
import com.amurcanov.tgwsproxy.CallGuideActivity
import java.util.concurrent.atomic.AtomicLong
import java.io.IOException
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import androidx.core.content.edit
import androidx.core.net.toUri
import androidx.core.view.WindowCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import com.amurcanov.tgwsproxy.DEFAULT_THEME_PALETTE
import com.amurcanov.tgwsproxy.SettingsStore
import dev.wendercurent.tgws.turndiag.CallRouteService
import dev.wendercurent.tgws.turndiag.OfficialTelegram
import dev.wendercurent.tgws.turndiag.PersonalProfiles
import kotlinx.coroutines.*

// Render the first frame with the same palette as the caller, even when the
// phone is in light mode and TGWS has an explicit dark theme (or vice versa).
@Composable
internal fun callsLauncher(): (Boolean) -> Unit {
    val context = LocalContext.current
    val appearance = LocalAppearance.current
    val background = MaterialTheme.colorScheme.background.toArgb()
    return { start ->
        context.startActivity(PersonalCallsActivity.intent(context, start, appearance, background))
    }
}

class PersonalCallsActivity : ComponentActivity() {
    companion object {
        private const val START = "personal_start"
        private const val MODE = "calls.theme"
        private const val DYNAMIC = "calls.dynamic"
        private const val PALETTE = "calls.palette"
        private const val BACKGROUND = "calls.background"

        internal fun intent(context: Context, start: Boolean, appearance: AppAppearance, background: Int): Intent =
            Intent(context, PersonalCallsActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NO_ANIMATION)
                .putExtra(START, start)
                .putExtra(MODE, appearance.mode)
                .putExtra(DYNAMIC, appearance.dynamic)
                .putExtra(PALETTE, appearance.palette)
                .putExtra(BACKGROUND, background)
    }
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // The manifest enables this component from API 26; also guard the host
        // before any credential or VPN code runs if the component is overridden.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            finish()
            return
        }
        if (intent.hasExtra(BACKGROUND)) {
            window.setBackgroundDrawable(ColorDrawable(intent.getIntExtra(BACKGROUND, 0)))
        }
        if (Build.VERSION.SDK_INT >= 34) {
            overrideActivityTransition(OVERRIDE_TRANSITION_OPEN, 0, 0)
            overrideActivityTransition(OVERRIDE_TRANSITION_CLOSE, 0, 0)
        }
        WindowCompat.setDecorFitsSystemWindows(window, false)
        val startRequested = savedInstanceState == null && intent.getBooleanExtra(START, false)
        intent.removeExtra(START)
        setContent {
            val settings = remember { SettingsStore(this) }
            val theme by settings.themeMode.collectAsStateWithLifecycle(initialValue = intent.getStringExtra(MODE) ?: "system")
            val dynamic by settings.isDynamicColor.collectAsStateWithLifecycle(initialValue = intent.getBooleanExtra(DYNAMIC, false))
            val palette by settings.themePalette.collectAsStateWithLifecycle(initialValue = intent.getStringExtra(PALETTE) ?: DEFAULT_THEME_PALETTE)
            TgWsProxyTheme(theme, dynamic, palette) { PersonalCallsScreen(this, startRequested) }
        }
    }
    override fun finish() {
        super.finish()
        if (Build.VERSION.SDK_INT < 34) {
            @Suppress("DEPRECATION")
            overridePendingTransition(0, 0)
        }
    }
}

private enum class CallsPage { List, Add, Account, Project, Token, Fields, Import, Trial, TrialInput, Profile }
private val operationIds = AtomicLong()
private data class SessionRequest(val id: String, val ticket: Long, val trial: Boolean)
private data class Confirmation(val action: ProfileAction, val id: String, val session: Long)

internal fun routeMessage(code: String?): String = when {
    code == "expired" -> "Срок доступа истёк. Обновите доступ или импортируйте свежий профиль."
    code == "api_403" -> "rstream отклонил запрос. Проверьте выбранный проект и право ключа turn.credentials.create."
    code?.startsWith("unsigned_turn_") == true || code in listOf("api_401", "signed_turn_401", "signed_turn_441") ->
        "Сервис отклонил данные подключения. Проверьте профиль и ключ в кабинете провайдера."
    code == "signed_turn_486" -> "Сервис ограничил подключение. Проверьте активные подключения и условия проекта в кабинете."
    code == "api_429" -> "Сервис ограничил частоту запросов. Подождите перед повторной попыткой."
    code == "signed_turn_403" -> "Провайдер запретил этот маршрут. Проверьте настройки проекта и разрешённые адреса."
    code in listOf("invalid_project","api_404") -> "Проект не найден. Проверьте его идентификатор и доступ ключа."
    code == "invalid_token" -> "Введите ключ подключения, выпущенный в вашем проекте."
    code == "invalid_name" -> "Введите название профиля длиной до 80 символов."
    code == "invalid_server" -> "Проверьте адрес сервера и порт, выданные вашим провайдером."
    code == "tcp_only" -> "В профиле указан только TCP. Получите у провайдера адрес TURN/UDP."
    code == "cancelled" -> "Включение отменено. Вернитесь в TGWS и попробуйте снова."
    code == "no_profile" -> "Сначала настройте свой профиль."
    code in listOf("invalid_profile", "invalid_api_response", "invalid_expiry", "missing_udp_grant", "unsafe_host") -> "Проверьте содержимое профиля. Нужен выданный вашим сервисом TURN-профиль с доступным UDP-адресом."
    code == "tls_only" -> "Этот профиль содержит только TURNS. Для звонков в этой версии нужен разрешённый TURN/UDP."
    code in listOf("api_tls", "api_5xx", "api_transient", "api_409", "api_network", "api_400") -> "Сервис сейчас не принял запрос. Проверьте доступ в интернет и настройки проекта, затем повторите."
    code == "store_unavailable" -> "Защищённое хранилище недоступно. Разблокируйте устройство и попробуйте снова."
    code in listOf("other_vpn", "vpn") -> "Уже работает другой VPN. Выключите его и повторите подключение."
    code in listOf("consent", "revoke") -> "Android не предоставил разрешение VPN. Нажмите «Включить», чтобы запросить его снова."
    code == "telegram" -> "Установите официальный Telegram и повторите подключение."
    code?.startsWith("network") == true -> "Изменилась сеть телефона. Проверьте Wi-Fi или мобильное подключение и включите маршрут снова."
    code in listOf("timeout_no_frame","timeout_partial_frame","no_reply") -> "Не получен ответ от маршрута. Проверьте сеть и доступ к провайдеру."
    code == "deadline" -> "Сервер не ответил вовремя. Проверьте сеть и повторите попытку."
    code in listOf("time","quota","byte_budget") -> "Достигнут предел проверки по времени или объёму данных."
    code == "tcp" -> "Telegram попытался использовать TCP. Этот маршрут передаёт UDP, поэтому TGWS выключил его."
    code == "scope" -> "Получен трафик за пределами этого маршрута. TGWS выключил подключение."
    code == "release_unconfirmed" -> "Сервер не подтвердил освобождение тестового подключения. Проверьте сеть перед повторной попыткой."
    code == "busy" -> "Дождитесь окончания текущей проверки или выключите маршрут."
    code == "user" -> "Вы отключили маршрут."
    code == "profile_changed" -> "Профиль изменился. Откройте настройки снова."
    else -> "Не удалось выполнить операцию. Проверьте сеть, профиль и доступ к провайдеру."
}

internal fun openOfficialPage(activity: Activity, url: String) {
    try {
        activity.startActivity(Intent(Intent.ACTION_VIEW, url.toUri()).addCategory(Intent.CATEGORY_BROWSABLE))
    } catch (_: RuntimeException) {
        Toast.makeText(activity, "Не удалось открыть браузер.", Toast.LENGTH_SHORT).show()
    }
}

private fun visibleVpn(context: Context): Boolean {
    val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return true
    return cm.allNetworks.any { cm.getNetworkCapabilities(it)?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true }
}


@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun CallsScaffold(busy: Boolean, notice: String, failed: Boolean, backEnabled: Boolean,
                           back: () -> Unit, content: @Composable ColumnScope.() -> Unit) {
    val focus = LocalFocusManager.current
    val snackbar = remember { SnackbarHostState() }
    Scaffold(snackbarHost = { SnackbarHost(snackbar, Modifier.imePadding()) }, topBar = {
        TopAppBar(title = { Text("Звонки Telegram", style = MaterialTheme.typography.titleLarge) },
            navigationIcon = { IconButton(onClick = back, enabled = backEnabled) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Назад") } },
            colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background))
    }, containerColor = MaterialTheme.colorScheme.background) { padding ->
        val scroll = rememberScrollState()
        LaunchedEffect(notice, failed) {
            if (notice.isBlank()) return@LaunchedEffect
            focus.clearFocus()
            if (failed) scroll.scrollTo(0)
            else snackbar.showSnackbar(notice, duration = SnackbarDuration.Short)
        }
        Box(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding(), contentAlignment = Alignment.TopCenter) {
            Column(Modifier.widthIn(max = 540.dp).fillMaxWidth().verticalScroll(scroll)
                .padding(start = 16.dp, end = 16.dp, top = 2.dp, bottom = 24.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
                if (failed && notice.isNotBlank()) Surface(color = MaterialTheme.colorScheme.errorContainer,
                    shape = RoundedCornerShape(18.dp)) {
                    Text(notice, Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Polite }.padding(14.dp))
                }
                content()
            }
        }
    }
}

@Composable
@RequiresApi(26)
private fun PersonalCallsScreen(activity: PersonalCallsActivity, startRequested: Boolean) {
    val scope = rememberCoroutineScope()
    val focus = LocalFocusManager.current
    val dark = MaterialTheme.colorScheme.background.luminance() < 0.5f
    val store = remember { PersonalProfiles(activity.applicationContext) }
    val drafts = rememberCallInputDraft(activity)
    val uiPrefs = remember { activity.getSharedPreferences("calls_ui", Context.MODE_PRIVATE) }
    var page by rememberSaveable { mutableStateOf(CallsPage.List) }
    var viewedId by rememberSaveable { mutableStateOf("") }
    var editingId by rememberSaveable { mutableStateOf("") }
    var provider by rememberSaveable { mutableStateOf("generic") }
    var profiles by remember { mutableStateOf(emptyList<PersonalProfiles.Info>()) }
    var loaded by remember { mutableStateOf(false) }
    var route by remember { mutableStateOf(RouteUi()) }
    var busy by remember { mutableStateOf(false) }
    var notice by remember { mutableStateOf("") }
    var failed by remember { mutableStateOf(false) }
    var autoStart by remember { mutableStateOf(startRequested) }
    var pending by remember { mutableStateOf<SessionRequest?>(null) }
    var explain by remember { mutableStateOf(false) }
    var awaitingConsent by remember { mutableStateOf(false) }
    var transient by remember { mutableStateOf<CallTrialProfile?>(null) }
    var confirmation by remember { mutableStateOf<Confirmation?>(null) }
    var renameId by rememberSaveable { mutableStateOf("") }
    var renameText by rememberSaveable { mutableStateOf("") }
    val locked = busy || pending != null
    val displayedRoute = route
    val selected = profiles.firstOrNull { it.selected }
    val current = profiles.firstOrNull { it.id == viewedId }
    val editing = profiles.firstOrNull { it.id == editingId }

    fun feedback(message: String, error: Boolean = false) { notice = message; failed = error }
    fun navigate(next: CallsPage) {
        if (next == CallsPage.Profile || next == CallsPage.List) drafts.discard()
        page = next
        notice = ""
        failed = false
    }
    suspend fun reload() { profiles = withContext(Dispatchers.IO) { store.list() }; loaded = true }
    fun task(action: suspend () -> Unit) {
        if (busy) return
        focus.clearFocus()
        busy = true
        notice = ""
        scope.launch {
            try { action() }
            catch (e: TimeoutCancellationException) { feedback("Не удалось дождаться завершения операции. Проверьте состояние подключения.", true) }
            catch (cancel: CancellationException) { throw cancel }
            catch (e: Exception) {
                val safe = e.message?.takeIf { it.matches(Regex("[a-z_0-9]{1,40}")) }
                val storage = PersonalProfiles.errorCode(e)
                feedback(routeMessage(if (storage in listOf("unknown","invalid_profile","io_error") && safe != null) safe else storage), true)
            } finally { busy = false }
        }
    }
    fun discardTrial() { transient?.clear(); transient = null }
    fun cancelRequest() {
        pending?.let { operationIds.compareAndSet(it.ticket, it.ticket + 1) }
        pending = null; explain = false; awaitingConsent = false; discardTrial()
    }
    fun back() {
        if (busy || awaitingConsent) return
        cancelRequest()
        when (page) {
            CallsPage.List -> activity.finish()
            CallsPage.Add, CallsPage.Profile -> navigate(CallsPage.List)
            CallsPage.Account, CallsPage.Trial -> navigate(CallsPage.Add)
            CallsPage.Project -> navigate(CallsPage.Account)
            CallsPage.Token -> navigate(CallsPage.Project)
            CallsPage.TrialInput -> navigate(CallsPage.Trial)
            CallsPage.Fields, CallsPage.Import -> navigate(if (editingId.isNotBlank()) CallsPage.Profile else if (page == CallsPage.Fields && provider == "rstream") CallsPage.Token else CallsPage.Add)
        }
    }
    fun launchGranted(req: SessionRequest) {
        if (pending != req || req.ticket != operationIds.get()) { cancelRequest(); return }
        task {
            var grant: CallTrialProfile? = null
            try {
                if (CallRouteService.active()) throw IOException("busy")
                if (req.trial) { grant = transient; transient = null }
                else withContext(Dispatchers.IO) {
                    if (store.info().id != req.id) throw IOException("profile_changed")
                    grant = store.prepare(req.id, false)
                    if (store.info().id != req.id) throw IOException("profile_changed")
                }
                val ready = grant ?: throw IOException("no_profile")
                if (operationIds.get() != req.ticket || pending != req) throw IOException("profile_changed")
                if (!activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) throw IOException("cancelled")
                val telegram = OfficialTelegram.installed(activity) ?: throw IOException("telegram")
                val session = CallRouteService.startSession(activity, ready, telegram, req.id, req.trial)
                grant = null // the service consumes even rejected handoffs
                if (session == 0L) throw IOException(CallRouteService.stopCode().ifBlank { "busy" })
                route = RouteUi.read()
                navigate(CallsPage.List)
                if (startRequested) activity.finish()
            } finally { grant?.clear(); pending = null; discardTrial() }
        }
    }
    val consent = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        val req = pending
        val expected = awaitingConsent
        awaitingConsent = false
        if (req != null && expected && result.resultCode == Activity.RESULT_OK) launchGranted(req)
        else { cancelRequest(); feedback(routeMessage("consent"), true) }
    }
    fun askAndroid(req: SessionRequest) {
        if (operationIds.get() != req.ticket || pending != req) { cancelRequest(); return }
        try {
            if (OfficialTelegram.installed(activity) == null) throw IOException("telegram")
            if (CallRouteService.active()) throw IOException("busy")
            if (visibleVpn(activity)) throw IOException("other_vpn")
            val intent = VpnService.prepare(activity)
            if (intent == null) launchGranted(req)
            else { awaitingConsent = true; consent.launch(intent) }
        } catch (e: Exception) {
            cancelRequest()
            feedback(routeMessage(if (e is IOException) e.message else "consent"), true)
        }
    }
    fun editProfile(info: PersonalProfiles.Info) {
        val latest = RouteUi.read()
        if (latest.busy && latest.owner == info.id) {
            feedback("Выключите этот маршрут перед обновлением данных.", true)
            return
        }
        viewedId = info.id
        editingId = info.id
        provider = info.provider
        navigate(if (info.kind == "import") CallsPage.Import else CallsPage.Fields)
        if (needsProfileUpdate(info)) feedback(updatePrompt(info), true)
    }
    fun enable(id: String, trial: Boolean = false) {
        if (pending != null) return
        if (!trial) {
            val info = profiles.firstOrNull { it.id == id } ?: return
            if (needsProfileUpdate(info)) { editProfile(info); return }
        }
        val req = SessionRequest(id, operationIds.incrementAndGet(), trial)
        pending = req
        if (uiPrefs.getBoolean("vpn_explained", false)) askAndroid(req) else explain = true
    }
    fun guide(slug: String) {
        activity.startActivity(Intent(activity, CallGuideActivity::class.java).putExtra("provider", slug).putExtra("dark", dark))
    }
    suspend fun awaitStop(ticket: Long) {
        if (ticket <= 0 || !CallRouteService.stopSession(ticket)) throw IOException("profile_changed")
        withTimeout(12_000) {
            while (CallRouteService.active() && CallRouteService.sessionId() == ticket) delay(100)
        }
        if (CallRouteService.active()) throw IOException("profile_changed")
        route = RouteUi.read()
    }
    fun runAction(action: ProfileAction, info: PersonalProfiles.Info) {
        if (locked) return
        val latest = RouteUi.read()
        when (action) {
            ProfileAction.Open -> { viewedId = info.id; navigate(CallsPage.Profile) }
            ProfileAction.Rename -> {
                renameId = info.id
                renameText = info.name
                notice = ""
                failed = false
            }
            ProfileAction.Remove -> confirmation = Confirmation(action, info.id, if (latest.busy && latest.owner == info.id) latest.session else 0)
            ProfileAction.OpenTelegram -> openOfficialTelegram(activity)
            ProfileAction.Stop -> {
                // This action belongs to the displayed profile and session, even if polling lags.
                if (latest.busy && latest.owner == info.id && latest.session == displayedRoute.session) {
                    CallRouteService.stopSession(displayedRoute.session)
                }
                route = RouteUi.read()
            }
            ProfileAction.Edit -> editProfile(info)
            ProfileAction.Enable -> enable(info.id)
            ProfileAction.Select -> task {
                operationIds.incrementAndGet()
                withContext(Dispatchers.IO) { store.select(info.id) }
                reload()
                navigate(CallsPage.List)
            }
            ProfileAction.Switch -> when (switchAction(info, latest, displayedRoute.session)) {
                ProfileAction.Edit -> editProfile(info)
                ProfileAction.Switch -> confirmation = Confirmation(action, info.id, latest.session)
                else -> {
                    route = latest
                    feedback("Состояние звонков изменилось. Проверьте выбранный профиль.", true)
                }
            }
        }
    }
    DisposableEffect(Unit) { onDispose { cancelRequest() } }
    LaunchedEffect(Unit) {
        activity.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            try { reload() } catch (c: CancellationException) { throw c }
            catch (e: Exception) { loaded = true; feedback(routeMessage(PersonalProfiles.errorCode(e)), true) }
            while (isActive) { route = RouteUi.read(); delay(550) }
        }
    }
    LaunchedEffect(loaded, selected?.id) {
        if (loaded && autoStart) { autoStart = false; if (selected != null && !CallRouteService.active()) enable(selected.id) }
    }
    BackHandler(enabled = busy || page != CallsPage.List || pending != null) { back() }
    key(page, editingId) {
        CallsScaffold(busy || !loaded, notice, failed, !busy && !awaitingConsent, ::back) {
            if (loaded) when (page) {
                CallsPage.List -> ProfileList(profiles, displayedRoute, locked,
                    { selected?.let { enable(it.id) } }, { CallRouteService.stopSession(displayedRoute.session); route = RouteUi.read() },
                    { openOfficialTelegram(activity) }, { editingId = ""; navigate(CallsPage.Add) }, ::runAction)
                CallsPage.Add -> SetupChoices({ slug ->
                    editingId = ""; provider = slug
                    navigate(when (slug) { "rstream" -> CallsPage.Account; "expressturn" -> CallsPage.Fields; else -> CallsPage.Import })
                }, { editingId = ""; navigate(CallsPage.Trial) })
                CallsPage.Account, CallsPage.Project, CallsPage.Token -> {
                    val step = when (page) { CallsPage.Account -> 1; CallsPage.Project -> 2; else -> 3 }
                    RstreamStep(step, { guide(when (step) { 2 -> "rstream-project"; 3 -> "rstream-key"; else -> "rstream" }) }, { openOfficialPage(activity, it) }) {
                        navigate(when (step) { 1 -> CallsPage.Project; 2 -> CallsPage.Token; else -> CallsPage.Fields })
                    }
                }
                CallsPage.Fields -> ProfileInputs(activity, provider, editing, locked, { guide(if (provider == "rstream") "rstream-project" else provider) }) { name, server, username, secret, byId ->
                    val oldId = editingId
                    task {
                        val id = withContext(Dispatchers.IO) {
                            when {
                                provider == "expressturn" && oldId.isEmpty() -> store.addExpress(name, server, username, secret)
                                provider == "expressturn" -> { store.updateExpress(oldId, server, username, secret); oldId }
                                oldId.isEmpty() -> store.addRstream(name, server, secret, byId)
                                else -> { store.updateRstream(oldId, server, secret, byId); oldId }
                            }
                        }
                        reload(); viewedId = id; navigate(CallsPage.Profile)
                        feedback(if (provider == "rstream") "rstream выдал доступ. Профиль сохранён." else "Данные сервера сохранены.")
                    }
                }
                CallsPage.Trial -> TrialExplanation({ openOfficialPage(activity, "https://rstream.io/tools/turn-server") }, { navigate(CallsPage.TrialInput) })
                CallsPage.Import, CallsPage.TrialInput -> {
                    val trial = page == CallsPage.TrialInput
                    ImportStep(activity, locked, provider, editing, trial, { guide(provider) }, { feedback(it, true) }) { name, bytes ->
                        if (busy || pending != null) { bytes.fill(0); return@ImportStep }
                        val oldId = editingId
                        if (trial) {
                            try {
                                discardTrial(); transient = CallTrialProfile.parse(bytes); enable("", true)
                            } catch (e: Exception) { feedback(routeMessage(PersonalProfiles.errorCode(e)), true) }
                            finally { bytes.fill(0) }
                        } else task {
                            val id = try { withContext(Dispatchers.IO) {
                                if (oldId.isEmpty()) store.addImport(name, provider, bytes)
                                else { store.updateImport(oldId, bytes); oldId }
                            } } finally { bytes.fill(0) }
                            reload(); viewedId = id; navigate(CallsPage.Profile)
                            feedback(if (oldId.isEmpty()) "Профиль сохранён." else "Данные доступа обновлены.")
                        }
                    }
                }
                CallsPage.Profile -> if (current == null) {
                    Body("Профиль больше не сохранён."); SubAction("Мои профили", { navigate(CallsPage.List) })
                } else ProfileDetails(current, route, locked,
                    check = { task {
                        withContext(Dispatchers.IO) { CallRouteService.checkPersonal(activity, store.prepare(current.id, false)) }
                        reload()
                        feedback("Сервер ответил и освободил тестовое подключение. Звонки остаются выключенными.")
                    } }, refresh = {
                        if (current.kind == "rstream") task {
                            withContext(Dispatchers.IO) { store.prepare(current.id, true).clear() }
                            reload(); feedback("rstream выдал новый доступ.")
                        } else runAction(ProfileAction.Edit, current)
                    }, guide = { guide(current.provider) }, cabinet = {
                        val url = when (current.provider) {
                            "rstream" -> "https://rstream.io/dashboard"
                            "cloudflare" -> "https://dash.cloudflare.com/"
                            "expressturn" -> "https://www.expressturn.com/"
                            "xirsys" -> "https://global.xirsys.net/dashboard/signin"
                            else -> null
                        }
                        if (url != null) openOfficialPage(activity, url)
                    }, action = { runAction(it, current) })
            }
        }
    }
    if (explain) AlertDialog(onDismissRequest = ::cancelRequest,
        title = { Text("Разрешить подключение для звонков?") },
        text = { Text("Для звонков TGWS использует системное VPN-подключение. Android может отключить другое VPN-приложение. Через маршрут проходит UDP-трафик официального Telegram к выбранным адресам, в том числе другие пакеты приложения.") },
        confirmButton = { TextButton(onClick = { explain = false; uiPrefs.edit { putBoolean("vpn_explained", true) }; pending?.let(::askAndroid) }) { Text("Продолжить") } },
        dismissButton = { TextButton(onClick = ::cancelRequest) { Text("Отмена") } })
    if (renameId.isNotBlank() && loaded) {
        fun dismissRename() {
            if (!busy) {
                renameId = ""
                renameText = ""
                failed = false
                notice = ""
            }
        }
        val missing = profiles.none { it.id == renameId }
        AlertDialog(
            onDismissRequest = ::dismissRename,
            title = { Text("Переименовать профиль") },
            text = {
                TgwsField(
                    renameText, { if (it.length <= 80) renameText = it }, "Название профиля",
                    enabled = !busy && !missing,
                    isError = missing || failed || renameText.isBlank(),
                    hint = when {
                        missing -> "Профиль больше не сохранён."
                        failed -> notice
                        renameText.isBlank() -> "Введите название профиля."
                        else -> null
                    },
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done)
                )
            },
            confirmButton = {
                TextButton(enabled = !busy && !missing && renameText.isNotBlank(), onClick = {
                    val id = renameId
                    val name = renameText.trim()
                    task {
                        withContext(Dispatchers.IO) { store.rename(id, name) }
                        reload()
                        renameId = ""
                        renameText = ""
                        feedback("Название изменено.")
                    }
                }) { Text("Сохранить") }
            },
            dismissButton = { TextButton(onClick = ::dismissRename, enabled = !busy) { Text("Отмена") } }
        )
    }
    confirmation?.let { dialog ->
        val target = profiles.firstOrNull { it.id == dialog.id } ?: return@let
        val remove = dialog.action == ProfileAction.Remove
        AlertDialog(onDismissRequest = { confirmation = null },
            title = { Text(if (remove) "Удалить профиль?" else "Сменить профиль?") },
            text = {
                Text(if (remove) {
                    (if (dialog.session > 0) "TGWS остановит подключение «" + target.name + "». " else "") +
                    "Данные этого профиля будут удалены с телефона. Ключ можно отдельно отозвать в кабинете провайдера."
                } else "TGWS остановит текущий маршрут и попробует подключить «${target.name}». Текущий звонок может прерваться.")
            }, confirmButton = { TextButton(onClick = {
                confirmation = null
                val operation = operationIds.incrementAndGet()
                task {
                    if (dialog.action == ProfileAction.Switch) {
                        // The target may have changed or expired while the dialog was open.
                        // Keep the old session intact until the fresh record passes preflight.
                        reload()
                        if (operation != operationIds.get()) throw IOException("profile_changed")
                        val fresh = profiles.firstOrNull { it.id == dialog.id } ?: throw IOException("profile_changed")
                        when (switchAction(fresh, RouteUi.read(), dialog.session)) {
                            ProfileAction.Edit -> { editProfile(fresh); return@task }
                            ProfileAction.Switch -> Unit
                            else -> throw IOException("profile_changed")
                        }
                    }
                    if (dialog.session > 0) awaitStop(dialog.session)
                    if (operation != operationIds.get()) throw IOException("profile_changed")
                    if (remove && CallRouteService.activeProfileId() == target.id) throw IOException("profile_changed")
                    withContext(Dispatchers.IO) {
                        if (remove) store.delete(target.id) else store.select(target.id)
                    }
                    reload(); navigate(CallsPage.List)
                    if (remove) feedback("Профиль удалён с телефона.")
                    if (dialog.action == ProfileAction.Switch && operation == operationIds.get()) {
                        // Start only after this task releases the UI operation lock.
                        scope.launch { yield(); if (operation == operationIds.get()) enable(target.id) }
                    }
                }
            }) { Text(if (remove) "Удалить" else "Переключиться") } },
            dismissButton = { TextButton(onClick = { confirmation = null }) { Text("Отмена") } })
    }
}
