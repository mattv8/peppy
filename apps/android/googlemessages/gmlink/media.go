package gmlink

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"go.mau.fi/mautrix-gmessages/pkg/libgm"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/events"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

const (
	rcsMediaMaxBytes        = 32 << 20
	rcsMediaTransferTimeout = 5 * time.Minute
)

var (
	errRcsMediaInputChanged     = errors.New("rcs_media_input_changed")
	rcsFullSizeImageRPCTimeout  = 5 * time.Second
	rcsFullSizeImageWaitTimeout = 6 * time.Second
)

type fullSizeMediaKey struct {
	conversationID  string
	messageID       string
	actionMessageID string
}

type fullSizeMediaRef struct {
	mediaID string
	key     []byte
	mime    string
	name    string
}

type rcsMediaResult struct {
	Code     string `json:"code"`
	MediaRef string `json:"media_ref,omitempty"`
	Size     int64  `json:"size,omitempty"`
}

type rcsMediaUploadRequest struct {
	Path string `json:"path"`
	MIME string `json:"mime"`
	Name string `json:"name"`
	Size int64  `json:"size"`
}

type rcsMediaDownloadRequest struct {
	MediaRef string `json:"media_ref"`
	DestPath string `json:"dest_path"`
	MaxBytes int64  `json:"max_bytes"`
}

func (link *Link) UploadRcsMedia(requestJSON string) string {
	var request rcsMediaUploadRequest
	if !strictMediaJSON(requestJSON, &request, "path", "mime", "name", "size") || request.Path == "" || request.MIME == "" || request.Name == "" || request.Size <= 0 {
		return mediaJSON(rcsMediaResult{Code: "invalid_request"})
	}
	if request.Size > rcsMediaMaxBytes {
		return mediaJSON(rcsMediaResult{Code: "too_large"})
	}
	if !allowedRcsMIME(request.MIME) {
		return mediaJSON(rcsMediaResult{Code: "not_allowed_mime"})
	}
	if !link.transferMu.TryLock() {
		return mediaJSON(rcsMediaResult{Code: "busy"})
	}
	defer link.transferMu.Unlock()
	ctx, cancel, upload := link.mediaRuntime()
	defer cancel()
	if upload == nil {
		return mediaJSON(rcsMediaResult{Code: "rejected"})
	}
	input, err := openRcsMediaInput(request.Path, request.Size, os.Open)
	if err != nil {
		return mediaJSON(rcsMediaResult{Code: "invalid_request"})
	}
	defer input.Close()
	data, err := readRcsMediaInput(ctx, input, request.Size)
	if err != nil {
		return mediaJSON(rcsMediaResult{Code: mediaErrorCode(ctx, err)})
	}
	media, err := upload(ctx, data, request.Name, request.MIME)
	if err != nil || media == nil {
		return mediaJSON(rcsMediaResult{Code: mediaErrorCode(ctx, err)})
	}
	ref, err := json.Marshal(rcsMediaReference{MediaID: media.GetMediaID(), Key: media.GetDecryptionKey(), MIME: media.GetMimeType(), Size: media.GetSize(), Name: media.GetMediaName()})
	if err != nil || !validNativeMedia(&rcsMediaReference{MediaID: media.GetMediaID(), Key: media.GetDecryptionKey(), MIME: media.GetMimeType(), Size: media.GetSize(), Name: media.GetMediaName()}) {
		return mediaJSON(rcsMediaResult{Code: "failed"})
	}
	return mediaJSON(rcsMediaResult{Code: "ok", MediaRef: string(ref)})
}

func (link *Link) DownloadRcsMedia(requestJSON string) string {
	var request rcsMediaDownloadRequest
	var media rcsMediaReference
	if !strictMediaJSON(requestJSON, &request, "media_ref", "dest_path", "max_bytes") || request.MediaRef == "" || request.DestPath == "" || request.MaxBytes <= 0 || request.MaxBytes > rcsMediaMaxBytes || json.Unmarshal([]byte(request.MediaRef), &media) != nil || !validNativeMedia(&media) {
		return mediaJSON(rcsMediaResult{Code: "invalid_request"})
	}
	if !media.ThumbnailOnly && media.Size > request.MaxBytes {
		return mediaJSON(rcsMediaResult{Code: "too_large"})
	}
	if !link.transferMu.TryLock() {
		return mediaJSON(rcsMediaResult{Code: "busy"})
	}
	defer link.transferMu.Unlock()
	if !filepath.IsAbs(request.DestPath) {
		return mediaJSON(rcsMediaResult{Code: "invalid_request"})
	}
	ctx, cancel, download := link.mediaDownloadRuntime()
	defer cancel()
	if download == nil {
		return mediaJSON(rcsMediaResult{Code: "rejected"})
	}
	mediaID, mediaKey := media.MediaID, media.Key
	upgraded := false
	if media.ThumbnailOnly && media.MessageID != "" && media.ActionMessageID != "" {
		if full, ok := link.requestFullSizeMedia(ctx, media.ConversationID, media.MessageID, media.ActionMessageID); ok && full.mime == media.MIME && full.name == media.Name {
			mediaID, mediaKey = full.mediaID, full.key
			upgraded = true
		}
	}
	if err := ctx.Err(); err != nil {
		return mediaJSON(rcsMediaResult{Code: mediaErrorCode(ctx, err)})
	}
	reader, err := download(ctx, mediaID, mediaKey)
	if upgraded && err != nil && ctx.Err() == nil {
		code := mediaDownloadErrorCode(ctx, err)
		if code == "not_found" || code == "expired" {
			if reader != nil {
				reader.Close()
			}
			reader, err = download(ctx, media.MediaID, media.Key)
		}
	}
	if err != nil || reader == nil {
		return mediaJSON(rcsMediaResult{Code: mediaDownloadErrorCode(ctx, err)})
	}
	defer reader.Close()
	temporary, err := os.CreateTemp(filepath.Dir(request.DestPath), ".rcs-media-*")
	if err != nil {
		return mediaJSON(rcsMediaResult{Code: "failed"})
	}
	temporaryPath := temporary.Name()
	defer os.Remove(temporaryPath)
	written, copyErr := io.Copy(temporary, io.LimitReader(contextReader{ctx: ctx, reader: reader}, request.MaxBytes+1))
	closeErr := temporary.Close()
	if copyErr != nil || closeErr != nil {
		return mediaJSON(rcsMediaResult{Code: mediaErrorCode(ctx, copyErr)})
	}
	if written > request.MaxBytes {
		return mediaJSON(rcsMediaResult{Code: "too_large"})
	}
	if written <= 0 {
		return mediaJSON(rcsMediaResult{Code: "failed"})
	}
	source, err := os.Open(temporaryPath)
	if err != nil {
		return mediaJSON(rcsMediaResult{Code: "failed"})
	}
	defer source.Close()
	destination, err := os.OpenFile(request.DestPath, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0600)
	if errors.Is(err, os.ErrExist) {
		return mediaJSON(rcsMediaResult{Code: "invalid_request"})
	}
	if err != nil {
		return mediaJSON(rcsMediaResult{Code: "failed"})
	}
	copied, copyErr := io.Copy(destination, contextReader{ctx: ctx, reader: source})
	closeErr = destination.Close()
	if copyErr != nil || closeErr != nil || copied != written {
		return mediaJSON(rcsMediaResult{Code: mediaErrorCode(ctx, copyErr)})
	}
	return mediaJSON(rcsMediaResult{Code: "ok", Size: written})
}

func (link *Link) mediaRuntime() (context.Context, context.CancelFunc, func(context.Context, []byte, string, string) (*gmproto.MediaContent, error)) {
	link.mu.Lock()
	defer link.mu.Unlock()
	ctx := link.runCtx
	if ctx == nil || (link.client == nil && link.uploadMedia == nil) {
		return context.Background(), func() {}, nil
	}
	upload := link.uploadMedia
	if upload == nil {
		client := link.client
		upload = client.UploadMedia
	}
	bounded, cancel := context.WithTimeout(ctx, rcsMediaTransferTimeout)
	return bounded, cancel, upload
}

func (link *Link) mediaDownloadRuntime() (context.Context, context.CancelFunc, func(context.Context, string, []byte) (io.ReadCloser, error)) {
	link.mu.Lock()
	defer link.mu.Unlock()
	ctx := link.runCtx
	if ctx == nil || (link.client == nil && link.downloadMedia == nil) {
		return context.Background(), func() {}, nil
	}
	download := link.downloadMedia
	if download == nil {
		client := link.client
		download = client.DownloadMedia
	}
	bounded, cancel := context.WithTimeout(ctx, rcsMediaTransferTimeout)
	return bounded, cancel, download
}

func (link *Link) mediaFullSizeRuntimeLocked() func(context.Context, string, string) (*gmproto.GetFullSizeImageResponse, error) {
	if link.closed || link.runCtx == nil || (link.client == nil && link.getFullSizeImage == nil) {
		return nil
	}
	if link.getFullSizeImage != nil {
		return link.getFullSizeImage
	}
	client := link.client
	return client.GetFullSizeImage
}

func (link *Link) registerFullSizeWaiter(conversationID, messageID, actionMessageID string) (chan fullSizeMediaRef, func()) {
	key := fullSizeMediaKey{conversationID: conversationID, messageID: messageID, actionMessageID: actionMessageID}
	ch := make(chan fullSizeMediaRef, 1)
	link.fullSizeMu.Lock()
	if link.fullSizeWaiters == nil {
		link.fullSizeWaiters = make(map[fullSizeMediaKey][]chan fullSizeMediaRef)
	}
	link.fullSizeWaiters[key] = append(link.fullSizeWaiters[key], ch)
	link.fullSizeMu.Unlock()
	return ch, func() {
		link.fullSizeMu.Lock()
		waiters := link.fullSizeWaiters[key]
		for i, candidate := range waiters {
			if candidate == ch {
				waiters = append(waiters[:i], waiters[i+1:]...)
				break
			}
		}
		if len(waiters) == 0 {
			delete(link.fullSizeWaiters, key)
		} else {
			link.fullSizeWaiters[key] = waiters
		}
		link.fullSizeMu.Unlock()
	}
}

func (link *Link) notifyFullSizeWaiters(message *gmproto.Message) {
	if message == nil || message.GetMessageID() == "" {
		return
	}
	link.fullSizeMu.Lock()
	defer link.fullSizeMu.Unlock()
	for key, waiters := range link.fullSizeWaiters {
		if key.messageID != message.GetMessageID() || (key.conversationID != "" && key.conversationID != message.GetConversationID()) {
			continue
		}
		var match, sole *gmproto.MessageInfo
		count := 0
		for _, info := range message.GetMessageInfo() {
			media := info.GetMediaContent()
			if media == nil {
				continue
			}
			count++
			sole = info
			if media.GetMediaID() != "" && len(media.GetDecryptionKey()) == 32 && info.GetActionMessageID() != "" && info.GetActionMessageID() == key.actionMessageID {
				match = info
			}
		}
		if match == nil && count == 1 && sole.GetActionMessageID() == "" && sole.GetMediaContent().GetMediaID() != "" && len(sole.GetMediaContent().GetDecryptionKey()) == 32 {
			match = sole
		}
		if match == nil {
			continue
		}
		media := match.GetMediaContent()
		mime := resolvedRcsMediaMIME(media)
		ref := fullSizeMediaRef{mediaID: media.GetMediaID(), key: append([]byte(nil), media.GetDecryptionKey()...), mime: mime, name: resolvedRcsMediaName(media, mime)}
		for _, ch := range waiters {
			select {
			case ch <- ref:
			default:
			}
		}
	}
}

func (link *Link) requestFullSizeMedia(ctx context.Context, conversationID, messageID, actionMessageID string) (fullSizeMediaRef, bool) {
	link.mu.Lock()
	available := link.mediaFullSizeRuntimeLocked() != nil
	link.mu.Unlock()
	if !available {
		return fullSizeMediaRef{}, false
	}

	waitCh, unregister := link.registerFullSizeWaiter(conversationID, messageID, actionMessageID)
	defer unregister()

	rpcCtx, rpcCancel := context.WithTimeout(ctx, rcsFullSizeImageRPCTimeout)
	if !link.lockRPC(rpcCtx) {
		rpcCancel()
		return fullSizeMediaRef{}, false
	}
	link.mu.Lock()
	fetchFullSize := link.mediaFullSizeRuntimeLocked()
	link.mu.Unlock()
	if fetchFullSize == nil {
		link.rpcMu.Unlock()
		rpcCancel()
		return fullSizeMediaRef{}, false
	}
	_, err := fetchFullSize(rpcCtx, messageID, actionMessageID)
	link.rpcMu.Unlock()
	rpcCancel()
	if err != nil {
		select {
		case full := <-waitCh:
			return full, true
		default:
			return fullSizeMediaRef{}, false
		}
	}

	timer := time.NewTimer(rcsFullSizeImageWaitTimeout)
	defer timer.Stop()
	select {
	case full := <-waitCh:
		return full, true
	case <-timer.C:
		return fullSizeMediaRef{}, false
	case <-ctx.Done():
		return fullSizeMediaRef{}, false
	}
}

func openRcsMediaInput(path string, expectedSize int64, openFile func(string) (*os.File, error)) (*os.File, error) {
	pathInfo, err := os.Lstat(path)
	if err != nil || !pathInfo.Mode().IsRegular() || pathInfo.Size() != expectedSize {
		return nil, errRcsMediaInputChanged
	}
	file, err := openFile(path)
	if err != nil {
		return nil, err
	}
	fileInfo, err := file.Stat()
	if err != nil || !fileInfo.Mode().IsRegular() || fileInfo.Size() != expectedSize || !os.SameFile(pathInfo, fileInfo) {
		file.Close()
		return nil, errRcsMediaInputChanged
	}
	return file, nil
}

func readRcsMediaInput(ctx context.Context, file *os.File, expectedSize int64) ([]byte, error) {
	data := make([]byte, 0, expectedSize)
	buffer := make([]byte, 32*1024)
	for int64(len(data)) <= expectedSize {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		remaining := expectedSize + 1 - int64(len(data))
		readSize := min(int64(len(buffer)), remaining)
		n, err := file.Read(buffer[:readSize])
		data = append(data, buffer[:n]...)
		if contextErr := ctx.Err(); contextErr != nil {
			return nil, contextErr
		}
		if int64(len(data)) > expectedSize {
			return nil, errRcsMediaInputChanged
		}
		if err == io.EOF {
			if int64(len(data)) != expectedSize {
				return nil, errRcsMediaInputChanged
			}
			return data, nil
		}
		if err != nil {
			return nil, err
		}
	}
	return nil, errRcsMediaInputChanged
}

type contextReader struct {
	ctx    context.Context
	reader io.Reader
}

func (reader contextReader) Read(data []byte) (int, error) {
	if err := reader.ctx.Err(); err != nil {
		return 0, err
	}
	n, err := reader.reader.Read(data)
	if contextErr := reader.ctx.Err(); contextErr != nil {
		return n, contextErr
	}
	return n, err
}

func allowedRcsMIME(mime string) bool {
	mime = strings.ToLower(mime)
	if mime == "image/heic" || mime == "image/heif" {
		return false
	}
	if mediaType, ok := libgm.MimeToMediaType[mime]; ok && mediaType.Type != 0 {
		return true
	}
	_, ok := libgm.MimeToMediaType[strings.Split(mime, "/")[0]]
	return ok && strings.Count(mime, "/") == 1
}

func rcsMediaFormat(mime string) gmproto.MediaFormats {
	mime = strings.ToLower(mime)
	mediaType := libgm.MimeToMediaType[mime]
	if mediaType.Type == 0 {
		mediaType = libgm.MimeToMediaType[strings.Split(mime, "/")[0]]
	}
	return mediaType.Type
}

var rcsFormatDefaults = func() map[gmproto.MediaFormats]libgm.MediaType {
	defaults := make(map[gmproto.MediaFormats]libgm.MediaType)
	keys := make([]string, 0, len(libgm.MimeToMediaType))
	for key := range libgm.MimeToMediaType {
		if strings.Contains(key, "/") {
			keys = append(keys, key)
		}
	}
	sort.Strings(keys)
	for _, key := range keys {
		mediaType := libgm.MimeToMediaType[key]
		mediaType.Format = key
		if _, exists := defaults[mediaType.Type]; !exists {
			defaults[mediaType.Type] = mediaType
		}
	}
	for key, mediaType := range libgm.MimeToMediaType {
		if !strings.Contains(key, "/") {
			if _, exists := defaults[mediaType.Type]; !exists {
				defaults[mediaType.Type] = mediaType
			}
		}
	}
	for format, mediaType := range libgm.FormatToMediaType {
		if _, exists := defaults[format]; exists {
			continue
		}
		if mediaType.Format == "" {
			if fallback, ok := defaults[mediaType.Type]; ok {
				mediaType.Format = fallback.Format
			}
		}
		defaults[format] = mediaType
	}
	return defaults
}()

func resolvedRcsMediaMIME(media *gmproto.MediaContent) string {
	if mime := media.GetMimeType(); mime != "" {
		return mime
	}
	if format := media.GetFormat(); format != 0 {
		if mediaType, ok := rcsFormatDefaults[format]; ok && mediaType.Format != "" {
			return mediaType.Format
		}
	}
	return "application/octet-stream"
}

func resolvedRcsMediaName(media *gmproto.MediaContent, mime string) string {
	if name := media.GetMediaName(); name != "" {
		return name
	}
	if ext := rcsMediaExtension(media.GetFormat(), mime); ext != "" {
		return "attachment." + ext
	}
	return "attachment.bin"
}

func rcsMediaExtension(format gmproto.MediaFormats, mime string) string {
	if mediaType, ok := libgm.MimeToMediaType[strings.ToLower(mime)]; ok && mediaType.Extension != "" {
		return mediaType.Extension
	}
	if format != 0 {
		if mediaType, ok := rcsFormatDefaults[format]; ok && mediaType.Extension != "" {
			return mediaType.Extension
		}
	}
	return ""
}

func strictMediaJSON(input string, output any, fields ...string) bool {
	decoder := json.NewDecoder(strings.NewReader(input))
	if token, err := decoder.Token(); err != nil || token != json.Delim('{') {
		return false
	}
	wanted := make(map[string]struct{}, len(fields))
	for _, field := range fields {
		wanted[field] = struct{}{}
	}
	values := make(map[string]json.RawMessage, len(fields))
	for decoder.More() {
		token, err := decoder.Token()
		field, ok := token.(string)
		if err != nil || !ok {
			return false
		}
		if _, ok := wanted[field]; !ok {
			return false
		}
		if _, duplicate := values[field]; duplicate {
			return false
		}
		var value json.RawMessage
		if decoder.Decode(&value) != nil || string(value) == "null" {
			return false
		}
		values[field] = value
	}
	if token, err := decoder.Token(); err != nil || token != json.Delim('}') || len(values) != len(fields) {
		return false
	}
	encoded, err := json.Marshal(values)
	return err == nil && decoder.Decode(&struct{}{}) == io.EOF && json.Unmarshal(encoded, output) == nil
}

func mediaErrorCode(ctx context.Context, err error) string {
	if errors.Is(ctx.Err(), context.DeadlineExceeded) {
		return "unknown"
	}
	if errors.Is(err, os.ErrNotExist) {
		return "not_found"
	}
	return "failed"
}

func mediaDownloadErrorCode(ctx context.Context, err error) string {
	if ctx.Err() != nil {
		return mediaErrorCode(ctx, err)
	}
	var httpErr events.HTTPError
	if errors.As(err, &httpErr) && httpErr.Resp != nil {
		switch httpErr.Resp.StatusCode {
		case http.StatusNotFound:
			return "not_found"
		case http.StatusGone:
			return "expired"
		case http.StatusUnauthorized:
			return "unauthorized"
		case http.StatusForbidden:
			return "auth"
		}
	}
	return mediaErrorCode(ctx, err)
}

func mediaJSON(result rcsMediaResult) string { value, _ := json.Marshal(result); return string(value) }
