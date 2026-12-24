package com.nexorai.nexbot.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp

/**
 * Tokens from `src/personal/vendor/rakazo/tokens.css` and the workspace
 * overrides in `src/personal/workspace.css` / `src/personal/identity.css`.
 * Keep these literals in step with the web UI: the phone and the desktop are
 * one product, and the design references live in `doc/ui/`.
 */
val LightColors = lightColorScheme(
    primary = Color(0xFF3569E8),
    onPrimary = Color(0xFFFFFFFF),
    primaryContainer = Color(0xFFEDF2FE),
    onPrimaryContainer = Color(0xFF131417),
    background = Color(0xFFFFFFFF),
    onBackground = Color(0xFF131417),
    surface = Color(0xFFFFFFFF),
    onSurface = Color(0xFF131417),
    surfaceVariant = Color(0xFFF2F3F5),
    onSurfaceVariant = Color(0xFF656A74),
    outline = Color(0x14000000),
    outlineVariant = Color(0x0F000000),
    error = Color(0xFFD1293D),
    onError = Color(0xFFFFFFFF),
    errorContainer = Color(0xFFFDECEF),
    onErrorContainer = Color(0xFF8C1D2A),
)

val DarkColors = darkColorScheme(
    primary = Color(0xFF3A6CF0),
    onPrimary = Color(0xFFFFFFFF),
    primaryContainer = Color(0xFF1F2A45),
    onPrimaryContainer = Color(0xFFEDEDF0),
    background = Color(0xFF161618),
    onBackground = Color(0xFFEDEDF0),
    surface = Color(0xFF1C1C1F),
    onSurface = Color(0xFFEDEDF0),
    surfaceVariant = Color(0xFF222226),
    onSurfaceVariant = Color(0xFF9A9CA4),
    outline = Color(0x14FFFFFF),
    outlineVariant = Color(0x0FFFFFFF),
    error = Color(0xFFFF6B78),
    onError = Color(0xFF131417),
    errorContainer = Color(0xFF3B1517),
    onErrorContainer = Color(0xFFFFB4BC),
)

/** Tokens Material 3 has no slot for; named as the web CSS names them. */
@Immutable
data class NexExtraColors(
    val sidebar: Color,
    val chatUserBubble: Color,
    /** `--primary`: NexBot blue for strong primary buttons. */
    val strong: Color,
    val onStrong: Color,
    val link: Color,
    val warning: Color,
    val success: Color,
    val loginBackground: Color,
    val statusWorking: Color,
    val statusApproval: Color,
    val statusFailed: Color,
    val statusOffline: Color,
)

val LightExtra = NexExtraColors(
    sidebar = Color(0xFFF5F6F8),
    chatUserBubble = Color(0xFFEDF2FE),
    strong = Color(0xFF3569E8),
    onStrong = Color(0xFFFFFFFF),
    link = Color(0xFF3569E8),
    warning = Color(0xFFA96A00),
    success = Color(0xFF12805C),
    loginBackground = Color(0xFFF5F6F8),
    statusWorking = Color(0xFF3569E8),
    statusApproval = Color(0xFFA96A00),
    statusFailed = Color(0xFFD1293D),
    statusOffline = Color(0xFF656A74),
)

val DarkExtra = NexExtraColors(
    sidebar = Color(0xFF111113),
    chatUserBubble = Color(0xFF1F2A45),
    strong = Color(0xFF3A6CF0),
    onStrong = Color(0xFFFFFFFF),
    link = Color(0xFF5B8CFF),
    warning = Color(0xFFF2B54A),
    success = Color(0xFF3CCF91),
    loginBackground = Color(0xFF161618),
    statusWorking = Color(0xFF5B8CFF),
    statusApproval = Color(0xFFF2B54A),
    statusFailed = Color(0xFFFF6B78),
    statusOffline = Color(0xFF9A9CA4),
)

val LocalNexExtra = staticCompositionLocalOf { LightExtra }

private val NexTypography = Typography().let { base ->
    base.copy(
        bodyLarge = base.bodyLarge.copy(fontSize = 14.sp, lineHeight = 25.sp),
        bodyMedium = base.bodyMedium.copy(fontSize = 13.sp, lineHeight = 20.sp),
        titleMedium = base.titleMedium.copy(fontSize = 15.sp, fontWeight = FontWeight.SemiBold),
        labelSmall = base.labelSmall.copy(fontSize = 10.sp, lineHeight = 14.sp),
    )
}

@Composable
fun NexTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    CompositionLocalProvider(LocalNexExtra provides if (darkTheme) DarkExtra else LightExtra) {
        MaterialTheme(
            colorScheme = if (darkTheme) DarkColors else LightColors,
            typography = NexTypography,
            content = content,
        )
    }
}

/** The web UI uses `font-weight: 650` for product names; Material has no 650. */
val BrandWeight = FontWeight(650)
