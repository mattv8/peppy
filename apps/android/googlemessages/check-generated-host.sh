#!/bin/sh
set -eu

aar=${1:-build/gmlink.aar}
classes=build/gmlink-classes.jar
signature=build/gmlink-host.signature
unzip -p "$aar" classes.jar > "$classes"
javap_cmd=${JAVA_HOME:+$JAVA_HOME/bin/}javap
"$javap_cmd" -classpath "$classes" dev.peppy.gmlink.gmlink.Host > "$signature"
grep -Eq 'event\(java\.lang\.String, java\.lang\.String, long, long, long\)' "$signature" || {
	printf '%s\n' 'generated Host.event lacks generation/revision' >&2
	return 1 2>/dev/null || exit 1
}
grep -Eq 'rcsEvent\(java\.lang\.String, long, long, long\)' "$signature" || {
	printf '%s\n' 'generated Host.rcsEvent lacks generation/revision' >&2
	return 1 2>/dev/null || exit 1
}
grep -Eq 'typingEvent\(java\.lang\.String, long, long, long\)' "$signature" || {
	printf '%s\n' 'generated Host.typingEvent lacks generation/revision' >&2
	return 1 2>/dev/null || exit 1
}
grep -Eq 'showEmoji\(java\.lang\.String, long, long\)' "$signature" || {
	printf '%s\n' 'generated Host.showEmoji lacks generation/revision' >&2
	return 1 2>/dev/null || exit 1
}
"$javap_cmd" -classpath "$classes" dev.peppy.gmlink.gmlink.Link > "$signature"
grep -Eq 'setTyping\(java\.lang\.String\)' "$signature" || {
	printf '%s\n' 'generated Link.setTyping is missing' >&2
	return 1 2>/dev/null || exit 1
}
grep -Eq 'ownerGeneration\(\)' "$signature" || {
	printf '%s\n' 'generated Link.ownerGeneration is missing' >&2
	return 1 2>/dev/null || exit 1
}
grep -Eq 'prepareReaction\(java\.lang\.String\)' "$signature" || {
	printf '%s\n' 'generated Link.prepareReaction is missing' >&2
	return 1 2>/dev/null || exit 1
}
grep -Eq 'commitPreparedReaction\(java\.lang\.String\)' "$signature" || {
	printf '%s\n' 'generated Link.commitPreparedReaction is missing' >&2
	return 1 2>/dev/null || exit 1
}
for method in prepareGroupMemberChange commitPreparedGroupMemberChange prepareGroupRename commitPreparedGroupRename uploadRcsMedia downloadRcsMedia createRcsGroup markConversationRead confirmConversationReadMarkers; do
	grep -Eq "${method}\\(java\\.lang\\.String\\)" "$signature" || {
		printf '%s\n' "generated Link.$method is missing" >&2
		return 1 2>/dev/null || exit 1
	}
done
grep -Eq 'pendingConversationReadMarkers\(\)' "$signature" || {
	printf '%s\n' 'generated Link.pendingConversationReadMarkers is missing' >&2
	return 1 2>/dev/null || exit 1
}
grep -Eq 'ensureConversationIndex\(\)' "$signature" || {
	printf '%s\n' 'generated Link.ensureConversationIndex is missing' >&2
	return 1 2>/dev/null || exit 1
}
