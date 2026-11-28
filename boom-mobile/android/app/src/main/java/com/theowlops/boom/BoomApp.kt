package com.theowlops.boom

import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Group
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationBarItemDefaults
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.theowlops.boom.api.BoomApiClient
import com.theowlops.boom.api.BoomApiService
import com.theowlops.boom.api.BotInfo
import com.theowlops.boom.data.DEFAULT_SERVER_URL
import com.theowlops.boom.data.SettingsRepository
import com.theowlops.boom.core.ui.motion.BoomEasing
import com.theowlops.boom.core.ui.motion.BoomMotion
import com.theowlops.boom.core.ui.motion.motionSpec
import com.theowlops.boom.feature.bots.BotListScreen
import com.theowlops.boom.feature.chat.ChatScreen
import com.theowlops.boom.feature.settings.SettingsScreen
import com.theowlops.boom.feature.setup.SetupWizard
import com.theowlops.boom.core.ui.theme.BoomTheme

/** Provided by [MainActivity]; gives [BoomApp] access to the backend API. */
val LocalBoomApi = staticCompositionLocalOf<BoomApiService> {
    error("LocalBoomApi not provided — wrap BoomApp in MainActivity's providers")
}

/** Provided by [MainActivity]; gives [BoomApp] access to app settings. */
val LocalSettingsRepository = staticCompositionLocalOf<SettingsRepository> {
    error("LocalSettingsRepository not provided — wrap BoomApp in MainActivity's providers")
}

private enum class Destination(
    val route: String,
    val label: String,
    val icon: ImageVector,
) {
    BOTS("bots", "Bot", Icons.Filled.Group),
    SETTINGS("settings", "Settings", Icons.Filled.Settings),
}

/**
 * App root: dark Material3 theme + roster-first navigation. Dependencies
 * arrive via CompositionLocals provided by [MainActivity].
 *
 * The app opens on the roster (Bot tab). Picking a bot pushes the chat as a
 * full-screen layer over the tab host — chat is not a bottom-bar
 * destination. System back (or tapping the chat header) pops back to the
 * roster instead of leaving the app. The bottom bar keeps two destinations,
 * Bot and Settings.
 *
 * Tab switching slides horizontally with a fade (300ms panel token, desktop
 * panel curve; snaps under reduced motion):
 * moving to a later tab slides left, moving back slides right. Both
 * destinations stay in the composition at all times, so per-tab state
 * (scroll position, form input, loaded roster) is never lost when switching.
 *
 * On first launch ([SettingsRepository.setupComplete] is false) the setup
 * wizard is shown instead of the navigation; once it persists the flag, the
 * flow below flips and the main UI appears automatically.
 */
@Composable
fun BoomApp() {
    val api = LocalBoomApi.current
    val repository = LocalSettingsRepository.current
    var current by remember { mutableStateOf(Destination.BOTS.route) }
    // The roster bot the pushed chat is scoped to (null = no chat open).
    // Set from the roster; the chat header and system back clear it.
    var selectedBot by remember { mutableStateOf<BotInfo?>(null) }
    val setupComplete by repository.setupComplete.collectAsStateWithLifecycle(initialValue = false)
    val haptics = LocalHapticFeedback.current

    BoomTheme {
        if (!setupComplete) {
            SetupWizard(
                onComplete = { /* setupComplete flow flips -> main UI shows */ },
                apiFactory = { url: String, token: String? -> BoomApiClient.create(url, token) },
                repo = repository,
            )
        } else {
            val serverUrl by repository.serverUrl
                .collectAsStateWithLifecycle(initialValue = DEFAULT_SERVER_URL)
            val chatOpen = selectedBot != null
            // System back while a chat is pushed returns to the roster
            // instead of finishing the activity.
            BackHandler(enabled = chatOpen) { selectedBot = null }
            Scaffold(
                bottomBar = {
                    // The pushed chat owns the whole screen — no bottom bar.
                    if (!chatOpen) {
                    // 9% hairline above the bar, so the #0e0e0e bar reads
                    // as a panel on the black canvas instead of floating.
                    Column {
                        HorizontalDivider(
                            color = MaterialTheme.colorScheme.outlineVariant,
                            thickness = 1.dp,
                        )
                        NavigationBar(containerColor = MaterialTheme.colorScheme.surface) {
                            Destination.entries.forEach { destination ->
                                val selected = current == destination.route
                                NavigationBarItem(
                                    selected = selected,
                                    onClick = {
                                        if (!selected) {
                                            haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                                            current = destination.route
                                        }
                                    },
                                    icon = {
                                        // NavigationBarItem has no indicator slot in
                                        // this Material3 version, so the animated
                                        // pill is layered behind the icon and the
                                        // built-in indicator is disabled below.
                                        Box(contentAlignment = Alignment.Center) {
                                            AnimatedTabIndicator(selected = selected)
                                            Icon(
                                                imageVector = destination.icon,
                                                contentDescription = destination.label,
                                            )
                                        }
                                    },
                                    label = { Text(destination.label) },
                                    colors = NavigationBarItemDefaults.colors(
                                        selectedIconColor = MaterialTheme.colorScheme.onSurface,
                                        selectedTextColor = MaterialTheme.colorScheme.onSurface,
                                        unselectedIconColor = MaterialTheme.colorScheme.onSurfaceVariant,
                                        unselectedTextColor = MaterialTheme.colorScheme.onSurfaceVariant,
                                        indicatorColor = Color.Transparent,
                                    ),
                                )
                            }
                        }
                    }
                    }
                },
            ) { innerPadding ->
                if (chatOpen) {
                    // Pushed chat: replaces the tab host entirely; the
                    // header tap and system back both return to the roster.
                    Box(modifier = Modifier.padding(innerPadding)) {
                        ChatScreen(
                            api = api,
                            serverUrl = serverUrl,
                            activeBot = selectedBot,
                            onOpenBotList = { selectedBot = null },
                        )
                    }
                } else {
                    TabHost(
                        current = current,
                        modifier = Modifier.padding(innerPadding),
                        botsContent = {
                            BotListScreen(
                                api = api,
                                selectedBotId = selectedBot?.id,
                                onBotSelected = { bot -> selectedBot = bot },
                            )
                        },
                        // Resetting setup flips setupComplete -> the wizard
                        // shows again automatically; no callback needed.
                        settingsContent = { SettingsScreen(repository = repository, api = api) },
                    )
                }
            }
        }
    }
}

/**
 * Animated indicator pill behind the tab icon: a Material3-sized pill
 * (64x32dp, secondaryContainer) that springs in with the desktop panel
 * spring (critically damped — no overshoot/bounce) and fades out when
 * the tab is deselected. Both specs collapse under reduced motion.
 */
@Composable
private fun AnimatedTabIndicator(selected: Boolean) {
    val scale by animateFloatAsState(
        targetValue = if (selected) 1f else 0.4f,
        animationSpec = motionSpec(BoomEasing.springPanel()),
        label = "tabIndicatorScale",
    )
    val alpha by animateFloatAsState(
        targetValue = if (selected) 1f else 0f,
        animationSpec = motionSpec(
            tween(durationMillis = BoomMotion.EnterSm, easing = BoomEasing.Standard),
        ),
        label = "tabIndicatorAlpha",
    )
    Box(
        modifier = Modifier
            .graphicsLayer {
                scaleX = scale
                scaleY = scale
                this.alpha = alpha
            }
            .size(width = 64.dp, height = 32.dp)
            .background(
                color = MaterialTheme.colorScheme.secondaryContainer,
                shape = RoundedCornerShape(16.dp),
            ),
    )
}

/**
 * Hosts both tab destinations in the composition permanently and cross-slides
 * between them. Because no screen ever leaves the composition, all
 * remembered state (scroll position, form input, loaded roster)
 * survives tab switches.
 *
 * Panels are ordered left-to-right as Bot, Settings: the current
 * panel rests at x=0 and the other parks one screen-width away
 * (earlier tabs to the left, later tabs to the right).
 */
@Composable
private fun TabHost(
    current: String,
    modifier: Modifier = Modifier,
    botsContent: @Composable () -> Unit,
    settingsContent: @Composable () -> Unit,
) {
    BoxWithConstraints(modifier = modifier.fillMaxSize()) {
        val widthPx = with(LocalDensity.current) { maxWidth.toPx() }
        val currentIndex = when (current) {
            Destination.SETTINGS.route -> 1
            else -> 0
        }
        val slideSpec = motionSpec(
            tween<Float>(
                durationMillis = BoomMotion.Panel,
                easing = BoomEasing.Panel,
            ),
        )

        // Bot list rests at x=0, parks one screen-width left per step away.
        val botsAlpha by animateFloatAsState(
            targetValue = if (currentIndex == 0) 1f else 0f,
            animationSpec = slideSpec,
            label = "botsTabAlpha",
        )
        val botsOffsetX by animateFloatAsState(
            targetValue = (0 - currentIndex) * widthPx,
            animationSpec = slideSpec,
            label = "botsTabOffsetX",
        )
        // Settings rests at x=0, parks one screen-width right per step away.
        val settingsAlpha by animateFloatAsState(
            targetValue = if (currentIndex == 1) 1f else 0f,
            animationSpec = slideSpec,
            label = "settingsTabAlpha",
        )
        val settingsOffsetX by animateFloatAsState(
            targetValue = (1 - currentIndex) * widthPx,
            animationSpec = slideSpec,
            label = "settingsTabOffsetX",
        )

        TabPanel(
            visible = currentIndex == 0,
            alpha = botsAlpha,
            offsetX = botsOffsetX,
            content = botsContent,
        )
        TabPanel(
            visible = currentIndex == 1,
            alpha = settingsAlpha,
            offsetX = settingsOffsetX,
            content = settingsContent,
        )
    }
}

/**
 * One tab layer: always composed (so its state is retained), translated and
 * faded via [graphicsLayer]. When invisible the layer is parked fully
 * off-screen — outside touch bounds — and hidden from accessibility services.
 */
@Composable
private fun TabPanel(
    visible: Boolean,
    alpha: Float,
    offsetX: Float,
    content: @Composable () -> Unit,
) {
    Box(
        modifier = Modifier
            .fillMaxSize()
            .graphicsLayer {
                this.alpha = alpha
                translationX = offsetX
            }
            .then(if (visible) Modifier else Modifier.clearAndSetSemantics { }),
    ) {
        content()
    }
}
