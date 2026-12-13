package com.amurcanov.tgwsproxy

import android.Manifest
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.PagerState
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape

import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.PowerSettingsNew
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.graphics.luminance

import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.text
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.amurcanov.tgwsproxy.ui.ConnectionTab
import com.amurcanov.tgwsproxy.ui.FloatingToolbar
import com.amurcanov.tgwsproxy.ui.InfoTab
import com.amurcanov.tgwsproxy.ui.LogsTab
import com.amurcanov.tgwsproxy.ui.SettingsTab
import com.amurcanov.tgwsproxy.ui.TgWsProxyTheme
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlin.math.abs

import java.util.Locale

class MainActivity : ComponentActivity() {

    override fun attachBaseContext(newBase: Context) {
        val prefs = newBase.getSharedPreferences("lang_prefs", Context.MODE_PRIVATE)
        val lang = prefs.getString("app_language", "ru") ?: "ru"
        val locale = Locale(lang)
        Locale.setDefault(locale)
        val config = android.content.res.Configuration(newBase.resources.configuration)
        config.setLocale(locale)
        super.attachBaseContext(newBase.createConfigurationContext(config))
    }

    private val ws80SettingsRequests = MutableStateFlow(0)

    private val requestPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) {}

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (intent.getBooleanExtra(ProxyService.EXTRA_OPEN_WS80_SETTINGS, false)) {
            ProxyService.clearWs80Suggestion(this)
            ws80SettingsRequests.value += 1
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        LogManager.attach(applicationContext)
        if (intent?.getBooleanExtra(ProxyService.EXTRA_OPEN_WS80_SETTINGS, false) == true) {
            ProxyService.clearWs80Suggestion(this)
            ws80SettingsRequests.value += 1
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            requestPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
        
        androidx.core.view.WindowCompat.setDecorFitsSystemWindows(window, false)

        setContent {
            val context = LocalContext.current
            val settingsStore = remember { SettingsStore(context) }
            val themeMode by settingsStore.themeMode
                .collectAsStateWithLifecycle(initialValue = "system")
            val isDynamicColor by settingsStore.isDynamicColor
                .collectAsStateWithLifecycle(initialValue = false)
            val themePalette by settingsStore.themePalette
                .collectAsStateWithLifecycle(initialValue = DEFAULT_THEME_PALETTE)
            val scope = rememberCoroutineScope()

            LaunchedEffect(settingsStore) {
                settingsStore.migrateLegacyDefaults()
                settingsStore.secrets.getOrCreate()
            }

            TgWsProxyTheme(themeMode = themeMode, dynamicColor = isDynamicColor, themePalette = themePalette) {
                Box(modifier = Modifier.fillMaxSize()) {
                    AppBackdrop(modifier = Modifier.matchParentSize())

                    Surface(
                        modifier = Modifier.fillMaxSize(),
                        color = Color.Transparent,
                        contentColor = MaterialTheme.colorScheme.onSurface
                    ) {
                        Box {
                            val openWs80RequestId by ws80SettingsRequests.collectAsStateWithLifecycle()
                            MainContent(settingsStore, openWs80RequestId = openWs80RequestId)

                            FloatingToolbar(
                                currentTheme = themeMode,
                                onThemeChange = { mode ->
                                    scope.launch { settingsStore.saveThemeMode(mode) }
                                },
                                isDynamicColor = isDynamicColor,
                                onDynamicColorChange = { dc ->
                                    scope.launch { settingsStore.saveDynamicColor(dc) }
                                },
                                currentPalette = themePalette,
                                onPaletteChange = { pal ->
                                    scope.launch { settingsStore.saveThemePalette(pal) }
                                }
                            )
                        }
                    }
                }
            }
        }
    }
}

private enum class NavItem(
    val labelRes: Int,
    val iconRes: androidx.compose.ui.graphics.vector.ImageVector
) {
    Proxy(R.string.nav_proxy, Icons.Default.PowerSettingsNew),
    Settings(R.string.settings, Icons.Default.Settings),
    Info(R.string.info, Icons.Default.Info),
    Logs(R.string.nav_logs, Icons.Default.Terminal)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MainContent(settingsStore: SettingsStore, openWs80RequestId: Int = 0) {
    val context = LocalContext.current
    val density = LocalDensity.current
    val scope = rememberCoroutineScope()
    var localWs80RequestId by remember { mutableIntStateOf(0) }
    val effectiveWs80RequestId = openWs80RequestId + localWs80RequestId
    val updateCheckIntervalHours: Int? by settingsStore.updateCheckIntervalHours
        .collectAsStateWithLifecycle(initialValue = null)
    val updateState: UpdateState? by settingsStore.updateState.collectAsStateWithLifecycle(initialValue = null)
    val updateLastCheckAt = updateState?.checkedAt
    val developerMode by settingsStore.developerMode.collectAsStateWithLifecycle(initialValue = false)
    val navItems = remember(developerMode) {
        if (developerMode) NavItem.entries else NavItem.entries.filterNot { it == NavItem.Logs }
    }
    val pager = rememberPagerState { navItems.size }
    val savedTabs = rememberSaveableStateHolder()
    val settingsTabIndex = remember(navItems) { navItems.indexOf(NavItem.Settings).coerceAtLeast(0) }

    LaunchedEffect(navItems.size) {
        if (pager.currentPage >= navItems.size) {
            pager.scrollToPage((navItems.size - 1).coerceAtLeast(0))
        }
    }

    LaunchedEffect(effectiveWs80RequestId) {
        if (effectiveWs80RequestId > 0) {
            pager.animateScrollToPage(settingsTabIndex)
        }
    }
    val safeBottomInset = with(density) { WindowInsets.safeDrawing.getBottom(density).toDp() }
    val keyboardVisible = WindowInsets.ime.getBottom(density) > 0
    val navOverlayReserve = safeBottomInset + 86.dp

    LaunchedEffect(updateCheckIntervalHours, updateLastCheckAt) {
        val interval = updateCheckIntervalHours ?: return@LaunchedEffect
        val lastCheckAt = updateLastCheckAt ?: return@LaunchedEffect
        if (interval == UPDATE_CHECK_NEVER) return@LaunchedEffect
        val intervalMillis = DEFAULT_UPDATE_CHECK_INTERVAL_HOURS * 60L * 60L * 1000L
        val nextCheckAt = lastCheckAt + intervalMillis
        delay((nextCheckAt - System.currentTimeMillis()).coerceIn(0L, intervalMillis))
        AppUpdateChecker.check(settingsStore)
    }

    Scaffold(
        contentWindowInsets = WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Top),
        containerColor = Color.Transparent,
    ) { padding ->
        Box(
            Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding)
        ) {
            HorizontalPager(
                state = pager,
                userScrollEnabled = !keyboardVisible,
                modifier = Modifier.fillMaxSize().then(
                    if (keyboardVisible) Modifier.imePadding() else Modifier.padding(bottom = navOverlayReserve)
                )
            ) { page ->
                val tab = navItems.getOrNull(page) ?: return@HorizontalPager
                savedTabs.SaveableStateProvider(tab.name) {
                    when (tab) {
                        NavItem.Proxy -> ConnectionTab(
                            settingsStore,
                            visible = pager.settledPage == page,
                            onOpenWs80Settings = { localWs80RequestId += 1 }
                        )
                        NavItem.Settings -> SettingsTab(settingsStore, openWs80RequestId = effectiveWs80RequestId)
                        NavItem.Logs -> if (pager.currentPage == page) LogsTab(settingsStore)
                        NavItem.Info -> InfoTab(settingsStore)
                    }
                }
            }

            if (!keyboardVisible) ProxyNavigationBar(
                navItems = navItems,
                pager = pager,
                updateAvailable = updateState?.release?.isAvailable() == true,
                onTabSelected = { index -> scope.launch { pager.animateScrollToPage(index) } },
                modifier = Modifier.align(Alignment.BottomCenter)
            )
        }
    }

}

@Composable
private fun ProxyNavigationBar(
    navItems: List<NavItem>,
    pager: PagerState,
    updateAvailable: Boolean,
    onTabSelected: (Int) -> Unit,
    modifier: Modifier = Modifier
) {
    val colors = MaterialTheme.colorScheme
    val shortInfoLabel = stringResource(R.string.nav_info_short)
    val useShortLabels = LocalDensity.current.fontScale >= 1.2f
    val isDark = colors.background.luminance() < 0.22f
    val selectedColor = colors.primary
    val unselectedColor = colors.onSurfaceVariant
    val shellColor = colors.surface
    val shellBorder = if (isDark) {
        colors.outlineVariant.copy(alpha = 0.42f)
    } else {
        colors.outline.copy(alpha = 0.16f)
    }
    val indicatorColor = if (isDark) {
        colors.primaryContainer.copy(alpha = 0.84f)
    } else {
        lerp(colors.primaryContainer, colors.surface, 0.18f).copy(alpha = 0.97f)
    }
    val selectedTab = pager.currentPage
    val position = (selectedTab + pager.currentPageOffsetFraction)
        .coerceIn(0f, navItems.lastIndex.toFloat())

    BoxWithConstraints(
        modifier = modifier
            .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom))
            .widthIn(max = 520.dp)
            .fillMaxWidth()
            .padding(horizontal = 16.dp, vertical = 8.dp)
    ) {
        val trackPadding = 8.dp
        val itemWidth = (maxWidth - trackPadding * 2) / navItems.size
        val indicatorOffset = trackPadding + itemWidth * position

        Surface(
            shape = RoundedCornerShape(18.dp),
            color = shellColor,
            border = BorderStroke(1.dp, shellBorder),
            tonalElevation = 0.dp,
            modifier = Modifier.fillMaxWidth()
        ) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(70.dp)
            ) {
                Surface(
                    shape = RoundedCornerShape(12.dp),
                    color = indicatorColor,
                    modifier = Modifier
                        .offset(x = indicatorOffset)
                        .padding(vertical = 6.dp)
                        .width(itemWidth)
                        .fillMaxHeight()
                ) {}

                Row(
                    modifier = Modifier
                        .fillMaxSize()
                        .padding(horizontal = trackPadding, vertical = 6.dp)
                ) {
                    navItems.forEachIndexed { index, item ->
                        val label = stringResource(item.labelRes)
                        val emphasis = (1f - abs(index - position)).coerceIn(0f, 1f)
                        val iconColor = lerp(unselectedColor, selectedColor, emphasis)

                        Column(
                            modifier = Modifier
                                .weight(1f)
                                .fillMaxHeight()
                                .clip(RoundedCornerShape(12.dp))
                                .selectable(
                                    selected = index == selectedTab,
                                    role = androidx.compose.ui.semantics.Role.Tab,
                                    onClick = { onTabSelected(index) }
                                ),
                            verticalArrangement = Arrangement.Center,
                            horizontalAlignment = Alignment.CenterHorizontally
                        ) {
                            Box {
                                Icon(
                                    imageVector = item.iconRes,
                                    contentDescription = null,
                                    modifier = Modifier.size(22.dp),
                                    tint = iconColor
                                )
                                if (updateAvailable && item == NavItem.Info) {
                                    Box(
                                        Modifier
                                            .align(Alignment.TopEnd)
                                            .size(7.dp)
                                            .clip(androidx.compose.foundation.shape.CircleShape)
                                            .background(selectedColor)
                                    )
                                }
                            }
                            Spacer(Modifier.height(4.dp))
                            Text(
                                text = if (useShortLabels && item == NavItem.Info) shortInfoLabel else label,
                                style = MaterialTheme.typography.labelSmall,
                                fontWeight = if (emphasis > 0.55f) FontWeight.SemiBold else FontWeight.Medium,
                                color = iconColor,
                                maxLines = 2,
                                textAlign = androidx.compose.ui.text.style.TextAlign.Center,
                                modifier = Modifier.clearAndSetSemantics { text = AnnotatedString(label) }
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun AppBackdrop(modifier: Modifier = Modifier) {
    val colors = MaterialTheme.colorScheme
    val dark = colors.background.luminance() < 0.22f
    Box(modifier.fillMaxSize().background(Brush.verticalGradient(
        listOf(
            lerp(colors.background, colors.secondary, if (dark) 0.06f else 0.07f),
            colors.background,
            lerp(colors.background, colors.surfaceVariant, if (dark) 0.22f else 0.12f)
        )
    )))
}
