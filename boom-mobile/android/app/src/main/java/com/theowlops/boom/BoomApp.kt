package com.theowlops.boom

import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Chat
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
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
import com.theowlops.boom.data.DEFAULT_SERVER_URL
import com.theowlops.boom.data.SettingsRepository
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
    CHAT("chat", "Chat", Icons.Filled.Chat),
    SETTINGS("settings", "Settings", Icons.Filled.Settings),
}

/** Duration of the tab-switch slide/fade, in milliseconds. */
private const val TAB_SWITCH_DURATION_MS = 300

/**
 * App root: dark Material3 theme + animated tab navigation between the chat
 * and settings destinations. Dependencies arrive via CompositionLocals
 * provided by [MainActivity].
 *
 * Tab switching slides horizontally with a fade (300ms, FastOutSlowInEasing):
 * Chat -> Settings slides left, Settings -> Chat slides right. Both
 * destinations stay in the composition at all times, so per-tab state
 * (chat messages, scroll position, form input) is never lost when switching.
 *
 * On first launch ([SettingsRepository.setupComplete] is false) the setup
 * wizard is shown instead of the navigation; once it persists the flag, the
 * flow below flips and the main UI appears automatically.
 */
@Composable
fun BoomApp() {
    val api = LocalBoomApi.current
    val repository = LocalSettingsRepository.current
    var current by remember { mutableStateOf(Destination.CHAT.route) }
    val setupComplete by repository.setupComplete.collectAsStateWithLifecycle(initialValue = false)
    val haptics = LocalHapticFeedback.current

    BoomTheme {
        if (!setupComplete) {
            SetupWizard(
                onComplete = { /* setupComplete flow flips -> main UI shows */ },
                apiFactory = BoomApiClient::create,
                repo = repository,
            )
        } else {
            val serverUrl by repository.serverUrl
                .collectAsStateWithLifecycle(initialValue = DEFAULT_SERVER_URL)
            Scaffold(
                bottomBar = {
                    NavigationBar {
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
                                    Icon(
                                        imageVector = destination.icon,
                                        contentDescription = destination.label,
                                    )
                                },
                                label = { Text(destination.label) },
                                indicator = { AnimatedTabIndicator(selected = selected) },
                            )
                        }
                    }
                },
            ) { innerPadding ->
                TabHost(
                    current = current,
                    modifier = Modifier.padding(innerPadding),
                    chatContent = { ChatScreen(api = api, serverUrl = serverUrl) },
                    // Resetting setup flips setupComplete -> the wizard
                    // shows again automatically; no callback needed.
                    settingsContent = { SettingsScreen(repository = repository) },
                )
            }
        }
    }
}

/**
 * Animated indicator pill for [NavigationBarItem]: a Material3-sized pill
 * (64x32dp, secondaryContainer) that springs in with a slight overshoot and
 * fades out when the tab is deselected.
 */
@Composable
private fun AnimatedTabIndicator(selected: Boolean) {
    val scale by animateFloatAsState(
        targetValue = if (selected) 1f else 0.4f,
        animationSpec = spring(
            dampingRatio = Spring.DampingRatioMediumBouncy,
            stiffness = Spring.StiffnessMedium,
        ),
        label = "tabIndicatorScale",
    )
    val alpha by animateFloatAsState(
        targetValue = if (selected) 1f else 0f,
        animationSpec = tween(durationMillis = 200, easing = FastOutSlowInEasing),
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
 * between them. Because neither screen ever leaves the composition, all
 * remembered state (messages, scroll position, text input) survives tab
 * switches.
 *
 * Direction: Chat -> Settings slides left (settings enters from the right);
 * Settings -> Chat slides right (chat enters from the left).
 */
@Composable
private fun TabHost(
    current: String,
    modifier: Modifier = Modifier,
    chatContent: @Composable () -> Unit,
    settingsContent: @Composable () -> Unit,
) {
    BoxWithConstraints(modifier = modifier.fillMaxSize()) {
        val widthPx = with(LocalDensity.current) { maxWidth.toPx() }
        val showingChat = current == Destination.CHAT.route
        val slideSpec = tween<Float>(
            durationMillis = TAB_SWITCH_DURATION_MS,
            easing = FastOutSlowInEasing,
        )

        // Chat rests at x=0, parks fully off-screen to the left.
        val chatAlpha by animateFloatAsState(
            targetValue = if (showingChat) 1f else 0f,
            animationSpec = slideSpec,
            label = "chatTabAlpha",
        )
        val chatOffsetX by animateFloatAsState(
            targetValue = if (showingChat) 0f else -widthPx,
            animationSpec = slideSpec,
            label = "chatTabOffsetX",
        )
        // Settings rests at x=0, parks fully off-screen to the right.
        val settingsAlpha by animateFloatAsState(
            targetValue = if (showingChat) 0f else 1f,
            animationSpec = slideSpec,
            label = "settingsTabAlpha",
        )
        val settingsOffsetX by animateFloatAsState(
            targetValue = if (showingChat) widthPx else 0f,
            animationSpec = slideSpec,
            label = "settingsTabOffsetX",
        )

        TabPanel(
            visible = showingChat,
            alpha = chatAlpha,
            offsetX = chatOffsetX,
            content = chatContent,
        )
        TabPanel(
            visible = !showingChat,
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
