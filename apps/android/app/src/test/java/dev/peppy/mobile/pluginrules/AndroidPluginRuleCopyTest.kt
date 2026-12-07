package dev.peppy.mobile.pluginrules

import android.content.Context
import androidx.test.core.app.ApplicationProvider
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class AndroidPluginRuleCopyTest {
    private val context: Context = ApplicationProvider.getApplicationContext()
    private val copy = AndroidPluginRuleCopy(context)

    @Test fun everyCatalogKeyResolvesToANonEmptyString() {
        val keys = PluginRuleText::class.java.declaredFields
            .filter { it.name.startsWith("KEY_") }
            .map { field -> field.isAccessible = true; field.get(null) as String }

        assertTrue("expected the plugin rule keys to be collected", keys.isNotEmpty())
        keys.forEach { key -> assertTrue("$key resolves to an empty string", copy[key].isNotEmpty()) }
    }

    @Test fun everyKeyMapsToItsOwnCatalogResource() {
        val ids = AndroidPluginRuleCopy.ids

        assertEquals(ids.size, ids.values.toSet().size)
        ids.forEach { (key, id) -> assertEquals("peppy_$key", context.resources.getResourceEntryName(id)) }
    }
}
