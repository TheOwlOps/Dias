package com.theowlops.boom.feature.settings

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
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
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.theowlops.boom.core.ui.motion.BoomEasing
import com.theowlops.boom.core.ui.motion.BoomMotion
import com.theowlops.boom.core.ui.motion.dialogEnterSpec
import com.theowlops.boom.core.ui.motion.dialogExitSpec
import com.theowlops.boom.core.ui.motion.isReducedMotion
import com.theowlops.boom.core.ui.motion.motionSpec
import com.theowlops.boom.data.DEFAULT_SERVER_URL
import com.theowlops.boom.data.PROVIDER_CATALOG
import com.theowlops.boom.data.SettingsRepository
import kotlinx.coroutines.launch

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
    var titleVisible by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) { titleVisible = true }
    val titleAlpha by animateFloatAsState(
        targetValue = if (titleVisible) 1f else 0f,
        animationSpec = motionSpec(
            tween(durationMillis = BoomMotion.Enter, easing = BoomEasing.Standard),
        ),
        label = "settingsTitleAlpha",
    )

    // Edit button: M3 ripple stays enabled (default indication, never disabled);
    // a subtle 0.96x press scale is layered on top via graphicsLayer.
    val editInteractions = remember { MutableInteractionSource() }
    val editPressed by editInteractions.collectIsPressedAsState()
    val editScale by animateFloatAsState(
        targetValue = if (editPressed) 0.96f else 1f,
        animationSpec = motionSpec(BoomEasing.springPanel()),
        label = "editPressScale",
    )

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
 * opens, staggered by [index] * [BoomMotion.StaggerStep] over the shared
 * 250ms entrance token. Under reduced motion only the fade remains.
 */
@Composable
private fun AnimatedSectionCard(
    index: Int,
    title: String,
    content: @Composable () -> Unit,
) {
    var visible by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) { visible = true }
    val progress by animateFloatAsState(
        targetValue = if (visible) 1f else 0f,
        animationSpec = motionSpec(
            tween(
                durationMillis = BoomMotion.Enter,
                delayMillis = index * BoomMotion.StaggerStep,
                easing = BoomEasing.Standard,
            ),
        ),
        label = "sectionCardProgress",
    )
    val reduced = isReducedMotion()
    SectionCard(
        title = title,
        modifier = Modifier.graphicsLayer {
            alpha = progress
            translationY = if (reduced) 0f else (1f - progress) * 16.dp.toPx()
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
 * Dialog with scale (0.95 → 1.0) + fade enter/exit animation: entrance is
 * the shared panel spring (dialog enter spec), exit is the 200ms
 * accelerating dialog-exit spec; under reduced motion both snap.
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
    val progress = remember { Animatable(0f) }
    var exitStarted by remember { mutableStateOf(false) }
    val reduced = isReducedMotion()

    // Enter animation on first composition.
    LaunchedEffect(Unit) {
        if (reduced) {
            progress.snapTo(1f)
        } else {
            progress.animateTo(1f, animationSpec = dialogEnterSpec())
        }
    }

    val dismiss: (() -> Unit) -> Unit = { action ->
        if (!exitStarted) {
            exitStarted = true
            scope.launch {
                if (reduced) {
                    progress.snapTo(0f)
                } else {
                    progress.animateTo(0f, animationSpec = dialogExitSpec())
                }
                action()
            }
        }
    }

    Dialog(onDismissRequest = { dismiss(onDismissRequest) }) {
        Box(
            modifier = Modifier.graphicsLayer {
                val s = 0.95f + 0.05f * progress.value
                scaleX = s
                scaleY = s
                alpha = progress.value
            },
        ) {
            content(dismiss)
        }
    }
}
