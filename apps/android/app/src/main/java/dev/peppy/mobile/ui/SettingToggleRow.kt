package dev.peppy.mobile.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.draw.clip
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.unit.dp

@Composable
internal fun SettingToggleRow(
    title: String,
    checked: Boolean,
    enabled: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    tag: String,
    subtitle: String? = null,
    subtitleTag: String = "$tag-subtitle",
    onClickLabel: String? = null,
    stateDescription: String? = null,
    titleTrailing: (@Composable () -> Unit)? = null,
    icon: ImageVector? = null,
) {
    val settingsStateDescription = stateDescription
    Row(
        Modifier.fillMaxWidth().defaultMinSize(minHeight = 64.dp).clip(RoundedCornerShape(8.dp)).toggleable(
            value = checked,
            enabled = enabled,
            role = Role.Switch,
            onValueChange = onCheckedChange,
        ).semantics {
            onClickLabel?.let { label ->
                onClick(label = label) {
                    if (enabled) {
                        onCheckedChange(!checked)
                        true
                    } else false
                }
            }
            settingsStateDescription?.let { this.stateDescription = it }
        }.testTag(tag).padding(vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        icon?.let {
            Icon(
                it,
                contentDescription = null,
                tint = MaterialTheme.colorScheme.onSurfaceVariant,
                modifier = Modifier.padding(end = 16.dp).size(24.dp),
            )
        }
        Column(Modifier.weight(1f).padding(end = 16.dp)) {
            if (titleTrailing == null) {
                Text(title, style = MaterialTheme.typography.bodyLarge)
            } else {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(title, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.bodyLarge)
                    InfoTargetFootprint { titleTrailing() }
                }
            }
            subtitle?.let { Text(it, Modifier.testTag(subtitleTag), color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyMedium) }
        }
        Switch(checked, onCheckedChange = null, enabled = enabled, modifier = Modifier.testTag("$tag-switch"))
    }
}
