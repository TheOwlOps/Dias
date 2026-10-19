package com.theowlops.boom.core.ui.theme

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

// ---------------------------------------------------------------------------
// Boom palette — monochrome, synced with the desktop app.
// Dark: background #1a1a1a, surface #1e1e1e / #232323.
// The only accent color is purple #8B7CFF ("bot is working").
// ---------------------------------------------------------------------------

// Single accent color (matches desktop "bot is working" purple).
private val BoomAccent = Color(0xFF8B7CFF)
private val BoomOnAccent = Color(0xFF14121F)
private val BoomAccentContainer = Color(0xFF2E2A4D)
private val BoomOnAccentContainer = Color(0xFFE4DFFF)

// --- Dark (default) ---
private val BoomDarkBackground = Color(0xFF1A1A1A)
private val BoomDarkSurface = Color(0xFF1E1E1E)
private val BoomDarkSurfaceVariant = Color(0xFF232323)
private val BoomDarkSurfaceContainer = Color(0xFF262626)
private val BoomDarkOnSurface = Color(0xFFE8E8E8)
private val BoomDarkOnSurfaceVariant = Color(0xFFA8A8A8)
private val BoomDarkOutline = Color(0xFF3A3A3A)

// --- Light ---
private val BoomLightBackground = Color(0xFFF7F7F7)
private val BoomLightSurface = Color(0xFFFFFFFF)
private val BoomLightSurfaceVariant = Color(0xFFF0F0F0)
private val BoomLightSurfaceContainer = Color(0xFFEAEAEA)
private val BoomLightOnSurface = Color(0xFF1A1A1A)
private val BoomLightOnSurfaceVariant = Color(0xFF5C5C5C)
private val BoomLightOutline = Color(0xFFD9D9D9)

private val BoomDarkColorScheme = darkColorScheme(
    primary = BoomAccent,
    onPrimary = BoomOnAccent,
    primaryContainer = BoomAccentContainer,
    onPrimaryContainer = BoomOnAccentContainer,
    secondary = BoomAccent,
    onSecondary = BoomOnAccent,
    secondaryContainer = BoomAccentContainer,
    onSecondaryContainer = BoomOnAccentContainer,
    tertiary = BoomAccent,
    background = BoomDarkBackground,
    onBackground = BoomDarkOnSurface,
    surface = BoomDarkSurface,
    onSurface = BoomDarkOnSurface,
    surfaceVariant = BoomDarkSurfaceVariant,
    onSurfaceVariant = BoomDarkOnSurfaceVariant,
    surfaceContainer = BoomDarkSurfaceContainer,
    surfaceContainerLow = BoomDarkSurface,
    surfaceContainerHigh = BoomDarkSurfaceVariant,
    outline = BoomDarkOutline,
    outlineVariant = BoomDarkSurfaceVariant,
)

private val BoomLightColorScheme = lightColorScheme(
    primary = BoomAccent,
    onPrimary = Color.White,
    primaryContainer = BoomOnAccentContainer,
    onPrimaryContainer = BoomOnAccent,
    secondary = BoomAccent,
    onSecondary = Color.White,
    secondaryContainer = BoomOnAccentContainer,
    onSecondaryContainer = BoomOnAccent,
    tertiary = BoomAccent,
    background = BoomLightBackground,
    onBackground = BoomLightOnSurface,
    surface = BoomLightSurface,
    onSurface = BoomLightOnSurface,
    surfaceVariant = BoomLightSurfaceVariant,
    onSurfaceVariant = BoomLightOnSurfaceVariant,
    surfaceContainer = BoomLightSurfaceContainer,
    surfaceContainerLow = BoomLightSurface,
    surfaceContainerHigh = BoomLightSurfaceVariant,
    outline = BoomLightOutline,
    outlineVariant = BoomLightSurfaceVariant,
)

// ---------------------------------------------------------------------------
// Shapes — synced with chat UI: 16dp cards, 20dp chat bubbles.
// ---------------------------------------------------------------------------
val BoomShapes = Shapes(
    extraSmall = RoundedCornerShape(8.dp),
    small = RoundedCornerShape(12.dp),
    medium = RoundedCornerShape(16.dp), // cards
    large = RoundedCornerShape(20.dp), // chat bubbles
    extraLarge = RoundedCornerShape(28.dp),
)

/** Corner radius for chat message bubbles (matches desktop). */
val BoomBubbleShape = RoundedCornerShape(20.dp)

/** Corner radius for cards. */
val BoomCardShape = RoundedCornerShape(16.dp)

// ---------------------------------------------------------------------------
// Typography — Material3 defaults with slightly taller body line height
// for comfortable chat reading.
// ---------------------------------------------------------------------------
private val BoomTypography: Typography
    @Composable
    get() {
        val base = MaterialTheme.typography
        return Typography(
            displayLarge = base.displayLarge,
            displayMedium = base.displayMedium,
            displaySmall = base.displaySmall,
            headlineLarge = base.headlineLarge,
            headlineMedium = base.headlineMedium,
            headlineSmall = base.headlineSmall,
            titleLarge = base.titleLarge,
            titleMedium = base.titleMedium,
            titleSmall = base.titleSmall,
            bodyLarge = base.bodyLarge.copy(lineHeight = 24.sp),
            bodyMedium = base.bodyMedium.copy(lineHeight = 22.sp),
            bodySmall = base.bodySmall.copy(lineHeight = 18.sp),
            labelLarge = base.labelLarge,
            labelMedium = base.labelMedium,
            labelSmall = base.labelSmall,
        )
    }

// ---------------------------------------------------------------------------
// Theme
// ---------------------------------------------------------------------------

private const val ThemeTransitionMs = 400

/**
 * Boom app theme. Follows the system dark/light setting by default.
 *
 * Theme switching is animated: every color in the active scheme is wrapped
 * in [animateColorAsState] with a 400ms FastOutSlowIn tween, so toggling
 * dark/light (or a system change) cross-fades smoothly instead of flashing.
 * Usage is unchanged — just call `BoomTheme { ... }`.
 */
@Composable
fun BoomTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    val target = if (darkTheme) BoomDarkColorScheme else BoomLightColorScheme

    // Animate the full color scheme on theme change.
    val primary by animateColorAsState(target.primary, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "primary")
    val onPrimary by animateColorAsState(target.onPrimary, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "onPrimary")
    val primaryContainer by animateColorAsState(target.primaryContainer, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "primaryContainer")
    val onPrimaryContainer by animateColorAsState(target.onPrimaryContainer, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "onPrimaryContainer")
    val secondary by animateColorAsState(target.secondary, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "secondary")
    val onSecondary by animateColorAsState(target.onSecondary, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "onSecondary")
    val tertiary by animateColorAsState(target.tertiary, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "tertiary")
    val background by animateColorAsState(target.background, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "background")
    val onBackground by animateColorAsState(target.onBackground, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "onBackground")
    val surface by animateColorAsState(target.surface, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "surface")
    val onSurface by animateColorAsState(target.onSurface, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "onSurface")
    val surfaceVariant by animateColorAsState(target.surfaceVariant, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "surfaceVariant")
    val onSurfaceVariant by animateColorAsState(target.onSurfaceVariant, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "onSurfaceVariant")
    val surfaceContainer by animateColorAsState(target.surfaceContainer, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "surfaceContainer")
    val surfaceContainerLow by animateColorAsState(target.surfaceContainerLow, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "surfaceContainerLow")
    val surfaceContainerHigh by animateColorAsState(target.surfaceContainerHigh, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "surfaceContainerHigh")
    val outline by animateColorAsState(target.outline, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "outline")
    val outlineVariant by animateColorAsState(target.outlineVariant, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "outlineVariant")

    val animatedScheme = if (darkTheme) {
        BoomDarkColorScheme.copy(
            primary = primary,
            onPrimary = onPrimary,
            primaryContainer = primaryContainer,
            onPrimaryContainer = onPrimaryContainer,
            secondary = secondary,
            onSecondary = onSecondary,
            tertiary = tertiary,
            background = background,
            onBackground = onBackground,
            surface = surface,
            onSurface = onSurface,
            surfaceVariant = surfaceVariant,
            onSurfaceVariant = onSurfaceVariant,
            surfaceContainer = surfaceContainer,
            surfaceContainerLow = surfaceContainerLow,
            surfaceContainerHigh = surfaceContainerHigh,
            outline = outline,
            outlineVariant = outlineVariant,
        )
    } else {
        BoomLightColorScheme.copy(
            primary = primary,
            onPrimary = onPrimary,
            primaryContainer = primaryContainer,
            onPrimaryContainer = onPrimaryContainer,
            secondary = secondary,
            onSecondary = onSecondary,
            tertiary = tertiary,
            background = background,
            onBackground = onBackground,
            surface = surface,
            onSurface = onSurface,
            surfaceVariant = surfaceVariant,
            onSurfaceVariant = onSurfaceVariant,
            surfaceContainer = surfaceContainer,
            surfaceContainerLow = surfaceContainerLow,
            surfaceContainerHigh = surfaceContainerHigh,
            outline = outline,
            outlineVariant = outlineVariant,
        )
    }

    MaterialTheme(
        colorScheme = animatedScheme,
        shapes = BoomShapes,
        typography = BoomTypography,
        content = content,
    )
}
