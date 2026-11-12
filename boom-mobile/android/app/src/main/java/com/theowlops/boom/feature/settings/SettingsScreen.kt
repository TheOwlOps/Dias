package com.theowlops.boom.feature.settings

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialogDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.theowlops.boom.data.DEFAULT_SERVER_URL
import com.theowlops.boom.data.PROVIDER_CATALOG
import com.theowlops.boom.data.SettingsRepository
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlin.math.abs

private const val APP_VERSION = "0.1.0"

/**
 * Post-setup settings: view/edit the server URL, see the current provider,
 * about info, and a reset action that clears the setup flag — [BoomApp]
 * observes the flag and shows the setup wizard again automatically.
 *
 * [onReshowWizard] is an optional hook for callers that host the wizard
 * themselves; it defaults to a no-op.
 */
@Composable
fun SettingsScreen(
    repository: SettingsRepository,
    onReshowWizard: () -> Unit = {},
) {
    val scope = rememberCoroutineScope()
    val serverUrl by repository.serverUrl.collectAsStateWithLifecycle(
        initialValue = DEFAULT_SERVER_URL,
    )
    val providerId by repository.providerId.collectAsStateWithLifecycle(initialValue = null)

    var showServerDialog by remember { mutableStateOf(false) }
    var showResetDialog by remember { mutableStateOf(false) }

    // Title fades in when the screen opens.
    var titleAlpha by remember { mutableFloatStateOf(0f) }
    LaunchedEffect(Unit) {
        animateEased(250) { titleAlpha = it }
    }

    // Edit button: M3 ripple stays enabled (default indication, never disabled);
    // a subtle 0.96x press scale is layered on top via graphicsLayer.
    val editInteractions = remember { MutableInteractionSource() }
    val editPressed by editInteractions.collectIsPressedAsState()
    var editScale by remember { mutableFloatStateOf(1f) }
    LaunchedEffect(editPressed) {
        val from = editScale
        val to = if (editPressed) 0.96f else 1f
        animateEased(120) { t -> editScale = from + (to - from) * t }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(24.dp),
    ) {
        Text(
            "Settings",
            style = MaterialTheme.typography.headlineMedium,
            modifier = Modifier.graphicsLayer { alpha = titleAlpha },
        )
        Spacer(Modifier.height(16.dp))

        // --- Server section -------------------------------------------------
        AnimatedSectionCard(index = 0, title = "Server") {
            Text(
                serverUrl,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(8.dp))
            Button(
                onClick = { showServerDialog = true },
                interactionSource = editInteractions,
            ) {
                Text(
                    "Edit",
                    modifier = Modifier.graphicsLayer {
                        scaleX = editScale
                        scaleY = editScale
                    },
                )
            }
        }
        Spacer(Modifier.height(12.dp))

        // --- Provider section -----------------------------------------------
        AnimatedSectionCard(index = 1, title = "Provider") {
            val providerName = PROVIDER_CATALOG.firstOrNull { it.id == providerId }?.name
                ?: providerId
                ?: "Not set"
            Text(
                providerName,
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(4.dp))
            Text(
                "To change the provider or its API key, re-run the setup wizard.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Spacer(Modifier.height(12.dp))

        // --- About section ---------------------------------------------------
        AnimatedSectionCard(index = 2, title = "About") {
            Text("Boom — AI agent harness", style = MaterialTheme.typography.bodyMedium)
            Text(
                "Version $APP_VERSION",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
        Spacer(Modifier.height(24.dp))

        // --- Danger zone ------------------------------------------------------
        TextButton(onClick = { showResetDialog = true }) {
            Text("Reset setup", color = MaterialTheme.colorScheme.error)
        }
    }

    if (showServerDialog) {
        ServerUrlDialog(
            currentUrl = serverUrl,
            onDismiss = { showServerDialog = false },
            onSave = { newUrl ->
                scope.launch {
                    repository.setServerUrl(newUrl)
                    showServerDialog = false
                }
            },
        )
    }

    if (showResetDialog) {
        ResetConfirmDialog(
            onDismiss = { showResetDialog = false },
            onConfirm = {
                scope.launch {
                    repository.setSetupComplete(false)
                    onReshowWizard()
                }
                showResetDialog = false
            },
        )
    }
}

/**
 * A settings [SectionCard] that fades in and slides up 16dp when the screen
 * opens, staggered by [index] * 60ms (250ms, fast-out-slow-in easing).
 */
@Composable
private fun AnimatedSectionCard(
    index: Int,
    title: String,
    content: @Composable () -> Unit,
) {
    var progress by remember { mutableFloatStateOf(0f) }
    LaunchedEffect(Unit) {
        delay(index * 60L)
        animateEased(250) { progress = it }
    }
    SectionCard(
        title = title,
        modifier = Modifier.graphicsLayer {
            alpha = progress
            translationY = (1f - progress) * 16.dp.toPx()
        },
        content = content,
    )
}

/** Labeled card used for each settings section. */
@Composable
private fun SectionCard(
    title: String,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    Card(
        modifier = modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp),
        border = BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
        colors = CardDefaults.cardColors(
            containerColor = MaterialTheme.colorScheme.surfaceContainerLow,
        ),
    ) {
        Column(modifier = Modifier.padding(16.dp)) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            Spacer(Modifier.height(8.dp))
            content()
        }
    }
}

/** Dialog to edit the backend server URL. */
@Composable
private fun ServerUrlDialog(
    currentUrl: String,
    onDismiss: () -> Unit,
    onSave: (String) -> Unit,
) {
    var url by remember(currentUrl) { mutableStateOf(currentUrl) }

    ScaleFadeDialog(onDismissRequest = onDismiss) { dismiss ->
        DialogPanel(
            title = "Server URL",
            body = {
                OutlinedTextField(
                    value = url,
                    onValueChange = { url = it },
                    label = { Text("Server URL") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
            },
            buttons = {
                TextButton(onClick = { dismiss(onDismiss) }) {
                    Text("Cancel")
                }
                TextButton(
                    onClick = { dismiss { onSave(url) } },
                    enabled = url.isNotBlank(),
                ) {
                    Text("Save")
                }
            },
        )
    }
}

/** Confirmation dialog shown before the destructive "Reset setup" action. */
@Composable
private fun ResetConfirmDialog(
    onDismiss: () -> Unit,
    onConfirm: () -> Unit,
) {
    ScaleFadeDialog(onDismissRequest = onDismiss) { dismiss ->
        DialogPanel(
            title = "Reset setup?",
            body = {
                Text(
                    "This clears the saved setup and shows the setup wizard again.",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            },
            buttons = {
                TextButton(onClick = { dismiss(onDismiss) }) {
                    Text("Cancel")
                }
                TextButton(onClick = { dismiss(onConfirm) }) {
                    Text("Reset", color = MaterialTheme.colorScheme.error)
                }
            },
        )
    }
}

/** M3 AlertDialog-styled panel (shape/colors/elevation match AlertDialogDefaults). */
@Composable
private fun DialogPanel(
    title: String,
    body: @Composable () -> Unit,
    buttons: @Composable RowScope.() -> Unit,
) {
    Surface(
        modifier = Modifier.fillMaxWidth(),
        shape = AlertDialogDefaults.shape,
        color = AlertDialogDefaults.containerColor,
        tonalElevation = AlertDialogDefaults.TonalElevation,
    ) {
        Column(modifier = Modifier.padding(24.dp)) {
            Text(
                title,
                style = MaterialTheme.typography.headlineSmall,
                color = AlertDialogDefaults.titleContentColor,
            )
            Spacer(Modifier.height(16.dp))
            body()
            Spacer(Modifier.height(24.dp))
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.End,
            ) {
                buttons()
            }
        }
    }
}

/**
 * Dialog with scale (0.95 → 1.0) + fade enter/exit animation, 200ms each.
 *
 * [content] receives an animated-dismiss function: call `dismiss { ... }` to
 * play the exit animation first and only then run the final action (hiding the
 * dialog, saving, ...). Back press and outside taps are routed through the
 * same animated dismiss.
 */
@Composable
private fun ScaleFadeDialog(
    onDismissRequest: () -> Unit,
    content: @Composable (dismiss: (() -> Unit) -> Unit) -> Unit,
) {
    val scope = rememberCoroutineScope()
    var progress by remember { mutableFloatStateOf(0f) }
    var exitStarted by remember { mutableStateOf(false) }

    // Enter animation on first composition.
    LaunchedEffect(Unit) {
        animateEased(200) { progress = it }
    }

    val dismiss: (() -> Unit) -> Unit = { action ->
        if (!exitStarted) {
            exitStarted = true
            scope.launch {
                val from = progress
                animateEased(200) { t -> progress = from * (1f - t) }
                action()
            }
        }
    }

    Dialog(onDismissRequest = { dismiss(onDismissRequest) }) {
        Box(
            modifier = Modifier.graphicsLayer {
                val s = 0.95f + 0.05f * progress
                scaleX = s
                scaleY = s
                alpha = progress
            },
        ) {
            content(dismiss)
        }
    }
}

/**
 * Drives [onFrame] every frame with an eased 0 → 1 progress over [durationMs].
 * The loop is a plain suspend function, so it cancels automatically with the
 * calling coroutine (LaunchedEffect / scope.launch).
 */
private suspend fun animateEased(durationMs: Int, onFrame: (eased: Float) -> Unit) {
    val startNanos = withFrameNanos { it }
    while (true) {
        val nowNanos = withFrameNanos { it }
        val raw = ((nowNanos - startNanos) / 1_000_000f / durationMs).coerceIn(0f, 1f)
        onFrame(fastOutSlowInEasing(raw))
        if (raw >= 1f) break
    }
}

/**
 * Cubic-bezier easing (0.4, 0.0, 0.2, 1.0) — the exact same curve as Compose's
 * FastOutSlowInEasing. Implemented locally because androidx.compose.animation
 * is not on this module's compile classpath (verified against the material3
 * Gradle module metadata); only compose-runtime (withFrameNanos) is used.
 */
private fun fastOutSlowInEasing(fraction: Float): Float {
    if (fraction <= 0f) return 0f
    if (fraction >= 1f) return 1f
    // Solve x(t) = fraction for t with Newton-Raphson, then return y(t).
    var t = fraction
    repeat(5) {
        val error = cubicBezier(t, 0.4f, 0.2f) - fraction
        val slope = cubicBezierDerivative(t, 0.4f, 0.2f)
        if (abs(slope) < 1e-6f) return@repeat
        t -= error / slope
    }
    return cubicBezier(t.coerceIn(0f, 1f), 0.0f, 1.0f)
}

private fun cubicBezier(t: Float, p1: Float, p2: Float): Float {
    val u = 1f - t
    return 3f * u * u * t * p1 + 3f * u * t * t * p2 + t * t * t
}

private fun cubicBezierDerivative(t: Float, p1: Float, p2: Float): Float {
    val u = 1f - t
    return 3f * u * u * p1 + 6f * u * t * (p2 - p1) + 3f * t * t * (1f - p2)
}
