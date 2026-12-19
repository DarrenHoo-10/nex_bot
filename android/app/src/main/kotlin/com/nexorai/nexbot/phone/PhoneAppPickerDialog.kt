package com.nexorai.nexbot.phone

import android.view.WindowManager
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.compose.ui.window.SecureFlagPolicy
import androidx.core.graphics.drawable.toBitmap
import com.nexorai.nexbot.ui.LocalNexExtra
import com.nexorai.nexbot.ui.SearchGlyph
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

@Composable
internal fun PhoneAppPickerDialog(
    request: PhoneAppPicker,
    onDismiss: () -> Unit,
    onRevoke: () -> Unit,
    onConfirm: (Set<String>) -> Unit,
) {
    var query by remember(request) { mutableStateOf("") }
    var onlySelected by remember(request) { mutableStateOf(false) }
    var selected by remember(request) { mutableStateOf(request.initialSelected) }
    val iconCache = remember(request) { HashMap<String, ImageBitmap?>() }

    val needle = remember(query) { query.trim() }
    val visible = remember(request.choices, needle, onlySelected, selected) {
        request.choices.filter { choice ->
            val matchesFilter = !onlySelected || choice.packageName in selected
            val matchesQuery = needle.isEmpty() ||
                choice.label.contains(needle, ignoreCase = true) ||
                choice.packageName.contains(needle, ignoreCase = true)
            matchesFilter && matchesQuery
        }
    }
    val allVisibleSelected = visible.isNotEmpty() && visible.all { it.packageName in selected }
    val bulkLabel = when {
        needle.isNotEmpty() -> if (allVisibleSelected) "取消当前" else "全选当前"
        onlySelected -> "清空"
        allVisibleSelected -> "取消全选"
        else -> "全选"
    }

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(
            dismissOnBackPress = true,
            dismissOnClickOutside = true,
            securePolicy = SecureFlagPolicy.SecureOn,
            usePlatformDefaultWidth = false,
            decorFitsSystemWindows = false,
        ),
    ) {
        val dialogWindow = (LocalView.current.parent as? DialogWindowProvider)?.window
        @Suppress("DEPRECATION")
        SideEffect {
            dialogWindow?.let { window ->
                window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
                window.decorView.filterTouchesWhenObscured = true
                window.setDimAmount(0.55f)
                window.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
            }
        }

        val colors = MaterialTheme.colorScheme
        val extra = LocalNexExtra.current
        val focusManager = LocalFocusManager.current

        Box(
            modifier = Modifier
                .fillMaxSize()
                .statusBarsPadding()
                .clickable(
                    interactionSource = remember { MutableInteractionSource() },
                    indication = null,
                    onClick = onDismiss,
                ),
            contentAlignment = Alignment.BottomCenter,
        ) {
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .fillMaxHeight(0.84f)
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                        onClick = {},
                    ),
                shape = RoundedCornerShape(topStart = 24.dp, topEnd = 24.dp),
                color = colors.surface,
                border = BorderStroke(1.dp, colors.outline),
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .navigationBarsPadding()
                        .imePadding(),
                ) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(top = 10.dp, bottom = 6.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Box(
                            modifier = Modifier
                                .size(width = 36.dp, height = 4.dp)
                                .clip(CircleShape)
                                .background(colors.onSurfaceVariant.copy(alpha = 0.28f)),
                        )
                    }

                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = 20.dp, end = 12.dp, top = 2.dp, bottom = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = "允许操作的应用",
                            fontSize = 17.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = colors.onSurface,
                        )
                        Spacer(Modifier.width(8.dp))
                        Surface(
                            shape = CircleShape,
                            color = if (selected.isNotEmpty()) colors.primary.copy(alpha = 0.14f) else colors.surfaceVariant,
                        ) {
                            Text(
                                text = "${selected.size}/${request.choices.size}",
                                fontSize = 12.sp,
                                fontWeight = FontWeight.Medium,
                                color = if (selected.isNotEmpty()) colors.primary else colors.onSurfaceVariant,
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 2.dp),
                            )
                        }
                        Spacer(Modifier.weight(1f))
                        Box(
                            modifier = Modifier
                                .size(34.dp)
                                .clip(CircleShape)
                                .clickable(onClick = onDismiss)
                                .semantics { contentDescription = "关闭" },
                            contentAlignment = Alignment.Center,
                        ) {
                            CloseGlyph(size = 15.dp, color = colors.onSurfaceVariant)
                        }
                    }

                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp)
                            .height(42.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .background(colors.surfaceVariant)
                            .border(1.dp, colors.outline, RoundedCornerShape(12.dp))
                            .padding(horizontal = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        SearchGlyph(size = 15.dp, color = colors.onSurfaceVariant)
                        Spacer(Modifier.width(8.dp))
                        BasicTextField(
                            value = query,
                            onValueChange = { query = it },
                            modifier = Modifier.weight(1f),
                            singleLine = true,
                            textStyle = TextStyle(fontSize = 14.sp, color = colors.onSurface),
                            cursorBrush = SolidColor(colors.primary),
                            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                            keyboardActions = KeyboardActions(onSearch = { focusManager.clearFocus() }),
                            decorationBox = { inner ->
                                Box(contentAlignment = Alignment.CenterStart) {
                                    if (query.isEmpty()) {
                                        Text(
                                            text = "搜索应用名称或包名",
                                            fontSize = 14.sp,
                                            color = colors.onSurfaceVariant,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                    inner()
                                }
                            },
                        )
                        if (query.isNotEmpty()) {
                            Box(
                                modifier = Modifier
                                    .size(28.dp)
                                    .clip(CircleShape)
                                    .clickable { query = "" }
                                    .semantics { contentDescription = "清除搜索" },
                                contentAlignment = Alignment.Center,
                            ) {
                                CloseGlyph(size = 12.dp, color = colors.onSurfaceVariant)
                            }
                        }
                    }

                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        FilterChipPill(
                            label = "全部",
                            active = !onlySelected,
                            onClick = { onlySelected = false },
                        )
                        Spacer(Modifier.width(8.dp))
                        FilterChipPill(
                            label = if (selected.isEmpty()) "已选" else "已选 ${selected.size}",
                            active = onlySelected,
                            onClick = { onlySelected = true },
                        )
                        Spacer(Modifier.weight(1f))
                        val bulkEnabled = visible.isNotEmpty()
                        Text(
                            text = bulkLabel,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            color = if (bulkEnabled) colors.primary else colors.onSurfaceVariant.copy(alpha = 0.45f),
                            modifier = Modifier
                                .clip(RoundedCornerShape(8.dp))
                                .clickable(enabled = bulkEnabled) {
                                    val visibleKeys = visible.mapTo(HashSet(visible.size)) { it.packageName }
                                    selected = if (allVisibleSelected) selected - visibleKeys else selected + visibleKeys
                                }
                                .padding(horizontal = 8.dp, vertical = 6.dp),
                        )
                    }

                    HorizontalDivider(color = colors.outline)

                    if (visible.isEmpty()) {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .weight(1f),
                            contentAlignment = Alignment.Center,
                        ) {
                            val emptyText = when {
                                request.choices.isEmpty() -> "没有可授权的应用"
                                needle.isNotEmpty() -> "没有匹配的应用"
                                onlySelected -> "暂未选择应用"
                                else -> "没有可授权的应用"
                            }
                            Text(emptyText, fontSize = 14.sp, color = colors.onSurfaceVariant)
                        }
                    } else {
                        LazyColumn(
                            modifier = Modifier
                                .fillMaxWidth()
                                .weight(1f),
                            contentPadding = PaddingValues(horizontal = 10.dp, vertical = 8.dp),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            items(visible, key = { it.packageName }) { choice ->
                                val isSelected = choice.packageName in selected
                                AppChoiceRow(
                                    choice = choice,
                                    selected = isSelected,
                                    iconCache = iconCache,
                                    onToggle = {
                                        selected = if (isSelected) selected - choice.packageName else selected + choice.packageName
                                    },
                                )
                            }
                        }
                    }

                    HorizontalDivider(color = colors.outline)

                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 16.dp, vertical = 12.dp),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (request.hasExistingGrant) {
                            Box(
                                modifier = Modifier
                                    .height(44.dp)
                                    .clip(RoundedCornerShape(22.dp))
                                    .background(colors.error.copy(alpha = 0.12f))
                                    .clickable(onClick = onRevoke)
                                    .padding(horizontal = 18.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = "撤销授权",
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = colors.error,
                                )
                            }
                        } else {
                            Box(
                                modifier = Modifier
                                    .height(44.dp)
                                    .clip(RoundedCornerShape(22.dp))
                                    .background(colors.surfaceVariant)
                                    .clickable(onClick = onDismiss)
                                    .padding(horizontal = 20.dp),
                                contentAlignment = Alignment.Center,
                            ) {
                                Text(
                                    text = "取消",
                                    fontSize = 14.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = colors.onSurface,
                                )
                            }
                        }

                        val canConfirm = selected.isNotEmpty()
                        Box(
                            modifier = Modifier
                                .weight(1f)
                                .height(44.dp)
                                .clip(RoundedCornerShape(22.dp))
                                .background(if (canConfirm) extra.strong else extra.strong.copy(alpha = 0.3f))
                                .clickable(enabled = canConfirm) { onConfirm(selected) },
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = if (canConfirm) "继续 (${selected.size})" else "继续",
                                fontSize = 14.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = if (canConfirm) extra.onStrong else extra.onStrong.copy(alpha = 0.7f),
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun FilterChipPill(label: String, active: Boolean, onClick: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val extra = LocalNexExtra.current
    Surface(
        modifier = Modifier
            .clip(CircleShape)
            .clickable(onClick = onClick),
        shape = CircleShape,
        color = if (active) extra.strong else colors.surfaceVariant,
    ) {
        Text(
            text = label,
            fontSize = 12.sp,
            fontWeight = FontWeight.Medium,
            color = if (active) extra.onStrong else colors.onSurfaceVariant,
            modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
        )
    }
}

@Composable
private fun AppChoiceRow(
    choice: PhoneAppChoice,
    selected: Boolean,
    iconCache: MutableMap<String, ImageBitmap?>,
    onToggle: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val icon = rememberAppIcon(choice.packageName, iconCache)
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .background(if (selected) colors.primary.copy(alpha = 0.1f) else Color.Transparent)
            .toggleable(value = selected, role = Role.Checkbox, onValueChange = { onToggle() })
            .padding(horizontal = 10.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (icon != null) {
            Image(
                bitmap = icon,
                contentDescription = null,
                contentScale = ContentScale.Crop,
                modifier = Modifier
                    .size(38.dp)
                    .clip(RoundedCornerShape(10.dp)),
            )
        } else {
            Box(
                modifier = Modifier
                    .size(38.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .background(colors.surfaceVariant),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = choice.label.firstOrNull()?.uppercase() ?: "?",
                    fontSize = 15.sp,
                    fontWeight = FontWeight.SemiBold,
                    color = colors.onSurfaceVariant,
                )
            }
        }
        Spacer(Modifier.width(12.dp))
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = choice.label,
                fontSize = 15.sp,
                fontWeight = FontWeight.Medium,
                color = colors.onSurface,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                text = choice.packageName,
                fontSize = 12.sp,
                color = colors.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Spacer(Modifier.width(12.dp))
        Box(
            modifier = Modifier
                .size(22.dp)
                .clip(CircleShape)
                .background(if (selected) colors.primary else Color.Transparent)
                .border(
                    width = if (selected) 0.dp else 1.5.dp,
                    color = if (selected) Color.Transparent else colors.onSurfaceVariant.copy(alpha = 0.4f),
                    shape = CircleShape,
                ),
            contentAlignment = Alignment.Center,
        ) {
            if (selected) CheckGlyph(size = 12.dp, color = colors.onPrimary)
        }
    }
}

@Composable
private fun rememberAppIcon(packageName: String, cache: MutableMap<String, ImageBitmap?>): ImageBitmap? {
    val context = LocalContext.current
    val sizePx = with(LocalDensity.current) { 38.dp.roundToPx() }
    var bitmap by remember(packageName) { mutableStateOf(cache[packageName]) }
    LaunchedEffect(packageName, sizePx) {
        if (cache.containsKey(packageName)) {
            bitmap = cache[packageName]
            return@LaunchedEffect
        }
        val loaded = withContext(Dispatchers.IO) {
            runCatching {
                context.packageManager.getApplicationIcon(packageName)
                    .toBitmap(sizePx, sizePx)
                    .asImageBitmap()
            }.getOrNull()
        }
        cache[packageName] = loaded
        bitmap = loaded
    }
    return bitmap
}

@Composable
private fun CloseGlyph(size: Dp, color: Color) {
    Canvas(Modifier.size(size)) {
        val stroke = this.size.width * 0.13f
        val pad = stroke
        drawLine(color, Offset(pad, pad), Offset(this.size.width - pad, this.size.height - pad), stroke, StrokeCap.Round)
        drawLine(color, Offset(this.size.width - pad, pad), Offset(pad, this.size.height - pad), stroke, StrokeCap.Round)
    }
}

@Composable
private fun CheckGlyph(size: Dp, color: Color) {
    Canvas(Modifier.size(size)) {
        val w = this.size.width
        val h = this.size.height
        val path = Path().apply {
            moveTo(w * 0.18f, h * 0.52f)
            lineTo(w * 0.42f, h * 0.76f)
            lineTo(w * 0.84f, h * 0.28f)
        }
        drawPath(path, color, style = Stroke(width = w * 0.18f, cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}
