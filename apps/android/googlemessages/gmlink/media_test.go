package gmlink

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"testing/synctest"
	"time"

	"go.mau.fi/mautrix-gmessages/pkg/libgm"
	gmcrypto "go.mau.fi/mautrix-gmessages/pkg/libgm/crypto"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/events"
	"go.mau.fi/mautrix-gmessages/pkg/libgm/gmproto"
)

func TestMediaDownloadErrorCode(t *testing.T) {
	for _, test := range []struct {
		name string
		err  error
		code string
	}{
		{"missing file", fmt.Errorf("wrapped: %w", os.ErrNotExist), "not_found"},
		{"wrapped gone", fmt.Errorf("wrapped: %w", events.HTTPError{Resp: &http.Response{StatusCode: http.StatusGone}}), "expired"},
		{"network", errors.New("network"), "failed"},
	} {
		t.Run(test.name, func(t *testing.T) {
			if code := mediaDownloadErrorCode(context.Background(), test.err); code != test.code {
				t.Fatalf("code=%q want=%q", code, test.code)
			}
		})
	}
}

func TestOpenRcsMediaInputRejectsReplacedPath(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "source.jpg")
	replacement := filepath.Join(dir, "replacement.jpg")
	if err := os.WriteFile(path, []byte("old"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(replacement, []byte("new"), 0600); err != nil {
		t.Fatal(err)
	}
	_, err := openRcsMediaInput(path, 3, func(name string) (*os.File, error) {
		if err := os.Rename(replacement, name); err != nil {
			return nil, err
		}
		return os.Open(name)
	})
	if !errors.Is(err, errRcsMediaInputChanged) {
		t.Fatalf("err=%v", err)
	}
}

func TestReadRcsMediaInputRejectsGrowth(t *testing.T) {
	path := filepath.Join(t.TempDir(), "source.jpg")
	if err := os.WriteFile(path, []byte("large"), 0600); err != nil {
		t.Fatal(err)
	}
	file, err := os.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	_, err = readRcsMediaInput(context.Background(), file, 4)
	if !errors.Is(err, errRcsMediaInputChanged) {
		t.Fatalf("err=%v", err)
	}
}

func TestUploadRcsMediaUsesBoundedTransferContext(t *testing.T) {
	path := filepath.Join(t.TempDir(), "source.jpg")
	if err := os.WriteFile(path, []byte("media"), 0600); err != nil {
		t.Fatal(err)
	}
	link := &Link{runCtx: context.Background()}
	calls := 0
	link.uploadMedia = func(ctx context.Context, _ []byte, _, _ string) (*gmproto.MediaContent, error) {
		calls++
		deadline, ok := ctx.Deadline()
		if !ok {
			t.Fatal("upload context has no deadline")
		}
		remaining := time.Until(deadline)
		if remaining < 4*time.Minute || remaining > 6*time.Minute {
			t.Fatalf("upload deadline remaining=%s", remaining)
		}
		return &gmproto.MediaContent{MediaID: "id", DecryptionKey: bytes.Repeat([]byte{1}, 32), MimeType: "image/jpeg", Size: 5, MediaName: "source.jpg"}, nil
	}
	result := link.UploadRcsMedia(`{"path":"` + path + `","mime":"image/jpeg","name":"source.jpg","size":5}`)
	var decoded rcsMediaResult
	if err := json.Unmarshal([]byte(result), &decoded); err != nil || calls != 1 || decoded.Code != "ok" || decoded.MediaRef == "" {
		t.Fatalf("result=%s calls=%d err=%v", result, calls, err)
	}
}

func TestDownloadRcsMediaUsesBoundedTransferContext(t *testing.T) {
	destination := filepath.Join(t.TempDir(), "download.jpg")
	link := &Link{runCtx: context.Background()}
	link.downloadMedia = func(ctx context.Context, _ string, _ []byte) (io.ReadCloser, error) {
		deadline, ok := ctx.Deadline()
		if !ok {
			t.Fatal("download context has no deadline")
		}
		remaining := time.Until(deadline)
		if remaining < 4*time.Minute || remaining > 6*time.Minute {
			t.Fatalf("download deadline remaining=%s", remaining)
		}
		return io.NopCloser(bytes.NewReader([]byte("media"))), nil
	}
	mediaRef, _ := json.Marshal(rcsMediaReference{MediaID: "id", Key: bytes.Repeat([]byte{1}, 32), MIME: "image/jpeg", Size: 5, Name: "source.jpg"})
	request, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(mediaRef), DestPath: destination, MaxBytes: rcsMediaMaxBytes})
	if result := link.DownloadRcsMedia(string(request)); result != `{"code":"ok","size":5}` {
		t.Fatalf("result=%s", result)
	}
}

func TestUploadRcsMediaPassesCancellationToTransfer(t *testing.T) {
	path := filepath.Join(t.TempDir(), "source.jpg")
	if err := os.WriteFile(path, []byte("media"), 0600); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	called := false
	link := &Link{runCtx: ctx}
	link.uploadMedia = func(ctx context.Context, _ []byte, _, _ string) (*gmproto.MediaContent, error) {
		called = true
		return nil, ctx.Err()
	}
	if result := link.UploadRcsMedia(`{"path":"` + path + `","mime":"image/jpeg","name":"source.jpg","size":5}`); result != `{"code":"failed"}` {
		t.Fatalf("result=%s", result)
	}
	if called {
		t.Fatal("upload ran after cancellation")
	}
}

func TestUploadRcsMediaRejectsOversizedDeclarationWithoutReadingFile(t *testing.T) {
	path := filepath.Join(t.TempDir(), "source.jpg")
	if err := os.WriteFile(path, []byte("small"), 0600); err != nil {
		t.Fatal(err)
	}
	result := (&Link{}).UploadRcsMedia(`{"path":"` + path + `","mime":"image/jpeg","name":"source.jpg","size":33554433}`)
	if result != `{"code":"too_large"}` {
		t.Fatalf("result=%s", result)
	}
}

func TestUploadRcsMediaRejectsHEIC(t *testing.T) {
	path := filepath.Join(t.TempDir(), "photo.heic")
	if err := os.WriteFile(path, []byte("x"), 0600); err != nil {
		t.Fatal(err)
	}
	result := (&Link{}).UploadRcsMedia(`{"path":"` + path + `","mime":"image/heic","name":"photo.heic","size":1}`)
	if result != `{"code":"not_allowed_mime"}` {
		t.Fatalf("result=%s", result)
	}
}

func TestRcsMediaTransferRoundTrip(t *testing.T) {
	dir := t.TempDir()
	source := filepath.Join(dir, "source.jpg")
	if err := os.WriteFile(source, []byte("media"), 0600); err != nil {
		t.Fatal(err)
	}
	link := &Link{runCtx: context.Background()}
	link.uploadMedia = func(_ context.Context, data []byte, name, mime string) (*gmproto.MediaContent, error) {
		return &gmproto.MediaContent{MediaID: "id", DecryptionKey: bytes.Repeat([]byte{1}, 32), MimeType: mime, Size: int64(len(data)), MediaName: name}, nil
	}
	link.downloadMedia = func(_ context.Context, _ string, _ []byte) (io.ReadCloser, error) {
		return io.NopCloser(bytes.NewReader([]byte("media"))), nil
	}
	var upload rcsMediaResult
	if err := json.Unmarshal([]byte(link.UploadRcsMedia(`{"path":"`+source+`","mime":"image/jpeg","name":"source.jpg","size":5}`)), &upload); err != nil || upload.Code != "ok" {
		t.Fatalf("upload=%#v err=%v", upload, err)
	}
	dest := filepath.Join(dir, "download.jpg")
	request, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: upload.MediaRef, DestPath: dest, MaxBytes: rcsMediaMaxBytes})
	if result := link.DownloadRcsMedia(string(request)); result != `{"code":"ok","size":5}` {
		t.Fatalf("download=%s", result)
	}
	if got, err := os.ReadFile(dest); err != nil || string(got) != "media" {
		t.Fatalf("file=%q err=%v", got, err)
	}
	if info, err := os.Stat(dest); err != nil || info.Mode().Perm() != 0600 {
		t.Fatalf("mode=%#o err=%v", info.Mode().Perm(), err)
	}
}

func TestDownloadRcsMediaUsesGuardedLibgmDownload(t *testing.T) {
	plaintext := []byte("media")
	key := bytes.Repeat([]byte{1}, 32)
	cryptor, err := gmcrypto.NewAESGCMHelper(key)
	if err != nil {
		t.Fatal(err)
	}
	ciphertext, err := cryptor.EncryptData(plaintext)
	if err != nil {
		t.Fatal(err)
	}
	var requests atomic.Int32
	server := httptest.NewTLSServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		if request.Method != http.MethodGet || request.URL.Path != "/upload" {
			t.Fatalf("method=%s path=%q", request.Method, request.URL.Path)
		}
		requests.Add(1)
		_, _ = writer.Write(ciphertext)
	}))
	defer server.Close()
	client := safetyClient(t, server, nil, nil)
	client.AuthData.TachyonAuthToken = []byte("synthetic")
	client.AuthData.Browser = &gmproto.Device{}
	link := &Link{client: client, runCtx: context.Background()}
	destination := filepath.Join(t.TempDir(), "download.jpg")
	mediaRef, err := json.Marshal(rcsMediaReference{MediaID: "media", Key: key, MIME: "image/jpeg", Size: int64(len(plaintext)), Name: "source.jpg"})
	if err != nil {
		t.Fatal(err)
	}
	request, err := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(mediaRef), DestPath: destination, MaxBytes: rcsMediaMaxBytes})
	if err != nil {
		t.Fatal(err)
	}
	if result := link.DownloadRcsMedia(string(request)); result != `{"code":"ok","size":5}` {
		t.Fatalf("result=%s", result)
	}
	if got, err := os.ReadFile(destination); err != nil || !bytes.Equal(got, plaintext) || requests.Load() != 1 {
		t.Fatalf("file=%q err=%v requests=%d", got, err, requests.Load())
	}
}

func TestGuardedMediaResponsesReturnFixedFailureCodes(t *testing.T) {
	key := bytes.Repeat([]byte{1}, 32)
	for _, test := range []struct {
		name   string
		status int
		body   []byte
		code   string
	}{
		{name: "not found", status: http.StatusNotFound, body: []byte("private"), code: "not_found"},
		{name: "gone", status: http.StatusGone, body: []byte("private"), code: "expired"},
		{name: "unauthorized", status: http.StatusUnauthorized, body: []byte("private"), code: "unauthorized"},
		{name: "forbidden", status: http.StatusForbidden, body: []byte("private"), code: "auth"},
		{name: "server error", status: http.StatusInternalServerError, body: []byte("private"), code: "failed"},
		{name: "chunk exponent overflow", status: http.StatusOK, body: []byte{0, 63, 0}, code: "failed"},
	} {
		t.Run(test.name, func(t *testing.T) {
			server := httptest.NewTLSServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
				if request.Method != http.MethodGet || request.URL.Path != "/upload" {
					t.Fatalf("method=%s path=%q", request.Method, request.URL.Path)
				}
				writer.WriteHeader(test.status)
				_, _ = writer.Write(test.body)
			}))
			defer server.Close()
			client := safetyClient(t, server, nil, nil)
			client.AuthData.TachyonAuthToken = []byte("synthetic")
			client.AuthData.Browser = &gmproto.Device{}
			link := &Link{client: client, runCtx: context.Background()}
			mediaRef, err := json.Marshal(rcsMediaReference{MediaID: "media", Key: key, MIME: "image/jpeg", Size: 1, Name: "source.jpg"})
			if err != nil {
				t.Fatal(err)
			}
			destination := filepath.Join(t.TempDir(), "download.jpg")
			request, err := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(mediaRef), DestPath: destination, MaxBytes: rcsMediaMaxBytes})
			if err != nil {
				t.Fatal(err)
			}
			if result := link.DownloadRcsMedia(string(request)); result != `{"code":"`+test.code+`"}` {
				t.Fatalf("result=%s", result)
			}
			if _, err := os.Stat(destination); !errors.Is(err, os.ErrNotExist) {
				t.Fatalf("destination err=%v", err)
			}
		})
	}
}

func TestGuardedFinalizeRejectsMissingMedia(t *testing.T) {
	var requests atomic.Int32
	server := httptest.NewTLSServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		if request.URL.Path != "/upload" {
			t.Fatalf("path=%q", request.URL.Path)
		}
		switch requests.Add(1) {
		case 1:
			writer.Header().Set("x-goog-upload-chunk-granularity", "1")
			writer.Header().Set("x-goog-upload-url", "https://instantmessaging-pa.googleapis.com/upload")
		case 2:
			_, _ = writer.Write([]byte{})
		}
	}))
	defer server.Close()
	client := safetyClient(t, server, nil, nil)
	client.AuthData.TachyonAuthToken = []byte("synthetic")
	client.AuthData.Browser = &gmproto.Device{}
	if _, err := client.UploadMedia(context.Background(), []byte("media"), "source.jpg", "image/jpeg"); err == nil || requests.Load() != 2 {
		t.Fatalf("err=%v requests=%d", err, requests.Load())
	}
}

func TestDownloadRcsMediaRejectsExistingDestination(t *testing.T) {
	dir := t.TempDir()
	destination := filepath.Join(dir, "download.jpg")
	if err := os.WriteFile(destination, []byte("existing"), 0600); err != nil {
		t.Fatal(err)
	}
	link := &Link{runCtx: context.Background()}
	link.downloadMedia = func(_ context.Context, _ string, _ []byte) (io.ReadCloser, error) {
		return io.NopCloser(bytes.NewReader([]byte("media"))), nil
	}
	mediaRef, _ := json.Marshal(rcsMediaReference{MediaID: "id", Key: bytes.Repeat([]byte{1}, 32), MIME: "image/jpeg", Size: 5, Name: "source.jpg"})
	request, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(mediaRef), DestPath: destination, MaxBytes: rcsMediaMaxBytes})
	if result := link.DownloadRcsMedia(string(request)); result != `{"code":"invalid_request"}` {
		t.Fatalf("result=%s", result)
	}
	if contents, err := os.ReadFile(destination); err != nil || string(contents) != "existing" {
		t.Fatalf("contents=%q err=%v", contents, err)
	}
}

func TestDownloadRcsMediaDoesNotOverwriteDestinationCreatedDuringTransfer(t *testing.T) {
	dir := t.TempDir()
	destination := filepath.Join(dir, "download.jpg")
	reader, writer := io.Pipe()
	opened := make(chan struct{})
	link := &Link{runCtx: context.Background()}
	link.downloadMedia = func(_ context.Context, _ string, _ []byte) (io.ReadCloser, error) {
		close(opened)
		return reader, nil
	}
	mediaRef, err := json.Marshal(rcsMediaReference{MediaID: "id", Key: bytes.Repeat([]byte{1}, 32), MIME: "image/jpeg", Size: 5, Name: "source.jpg"})
	if err != nil {
		t.Fatal(err)
	}
	request, err := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(mediaRef), DestPath: destination, MaxBytes: rcsMediaMaxBytes})
	if err != nil {
		t.Fatal(err)
	}
	result := make(chan string, 1)
	go func() { result <- link.DownloadRcsMedia(string(request)) }()
	recvWithin(t, opened, 5*time.Second)
	if err := os.WriteFile(destination, []byte("existing"), 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := writer.Write([]byte("media")); err != nil {
		t.Fatal(err)
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	if got := recvWithin(t, result, 5*time.Second); got != `{"code":"invalid_request"}` {
		t.Fatalf("result=%s", got)
	}
	contents, err := os.ReadFile(destination)
	if err != nil || string(contents) != "existing" {
		t.Fatalf("contents=%q err=%v", contents, err)
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	for _, entry := range entries {
		if entry.Name() != "download.jpg" {
			t.Fatalf("temporary file was not removed: %s", entry.Name())
		}
	}
}

func TestProjectRcsPartsCaptionAndAttachments(t *testing.T) {
	key := bytes.Repeat([]byte{1}, 32)
	body, attachments, ok := projectRcsParts("msg-1", []*gmproto.MessageInfo{
		{Data: &gmproto.MessageInfo_MessageContent{MessageContent: &gmproto.MessageContent{Content: "caption"}}},
		{Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{MediaID: "a", DecryptionKey: key, MimeType: "application/x-unknown", Size: 1, MediaName: "a"}}},
		{Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{MediaID: "b", DecryptionKey: key, MimeType: "image/jpeg", Size: rcsMediaMaxBytes + 1, MediaName: "b"}}},
	}, "")
	if !ok || body != "caption" || len(attachments) != 2 || attachments[0].Index != 0 || attachments[0].MediaRef == "" || !attachments[1].TooLarge || attachments[1].MediaRef != "" {
		t.Fatalf("body=%q attachments=%#v", body, attachments)
	}
}

func TestProjectRcsPartsRequiresCompleteManifest(t *testing.T) {
	key := bytes.Repeat([]byte{1}, 32)
	skeleton := &gmproto.MessageInfo{Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{}}}
	full := &gmproto.MessageInfo{Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{MediaID: "full", DecryptionKey: key}}}
	caption := &gmproto.MessageInfo{Data: &gmproto.MessageInfo_MessageContent{MessageContent: &gmproto.MessageContent{Content: "caption"}}}
	for _, tc := range []struct {
		infos []*gmproto.MessageInfo
		body  string
		ok    bool
	}{
		{[]*gmproto.MessageInfo{skeleton, full}, "", false},
		{[]*gmproto.MessageInfo{skeleton, full, caption}, "caption", true},
	} {
		body, attachments, ok := projectRcsParts("msg", tc.infos, "")
		if body != tc.body || ok != tc.ok || len(attachments) != 0 {
			t.Fatalf("body=%q attachments=%#v ok=%t", body, attachments, ok)
		}
	}
}

func TestProjectRcsPartsFormatOnlyText(t *testing.T) {
	media := &gmproto.MediaContent{Format: gmproto.MediaFormats_APP_TXT}
	mime := resolvedRcsMediaMIME(media)
	if name := resolvedRcsMediaName(media, mime); mime != "text/plain" || name != "attachment.txt" {
		t.Fatalf("mime=%q name=%q", mime, name)
	}
}

func TestProjectRcsPartsFullReferencesKeepActions(t *testing.T) {
	key := bytes.Repeat([]byte{1}, 32)
	a, b := "action-a", "action-b"
	infos := []*gmproto.MessageInfo{
		{ActionMessageID: &a, Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{MediaID: "a", DecryptionKey: key}}},
		{ActionMessageID: &b, Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{MediaID: "b", DecryptionKey: key}}},
	}
	_, attachments, ok := projectRcsParts("msg", infos, "")
	if !ok || len(attachments) != 2 {
		t.Fatalf("ok=%t attachments=%#v", ok, attachments)
	}
	for i, action := range []string{a, b} {
		var ref rcsMediaReference
		if err := json.Unmarshal([]byte(attachments[i].MediaRef), &ref); err != nil || attachments[i].Index != i || ref.ActionMessageID != action {
			t.Fatalf("index=%d ref=%#v err=%v", attachments[i].Index, ref, err)
		}
	}
}

func TestFullSizeWaiterCorrelation(t *testing.T) {
	key := bytes.Repeat([]byte{2}, 32)
	info := func(id, action string) *gmproto.MessageInfo {
		return &gmproto.MessageInfo{ActionMessageID: &action, Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{MediaID: id, DecryptionKey: key}}}
	}
	link := &Link{}
	ch, unregister := link.registerFullSizeWaiter("conversation", "message", "action")
	defer unregister()
	for _, event := range []*gmproto.Message{
		{ConversationID: "conversation", MessageID: "wrong", MessageInfo: []*gmproto.MessageInfo{info("wrong-message", "action")}},
		{ConversationID: "wrong", MessageID: "message", MessageInfo: []*gmproto.MessageInfo{info("wrong-conversation", "action")}},
		{ConversationID: "conversation", MessageID: "message", MessageInfo: []*gmproto.MessageInfo{info("wrong-action", "other")}},
		{ConversationID: "conversation", MessageID: "message", MessageInfo: []*gmproto.MessageInfo{info("ambiguous-a", ""), info("ambiguous-b", "")}},
	} {
		link.notifyFullSizeWaiters(event)
		select {
		case got := <-ch:
			t.Fatalf("unexpected match: %q", got.mediaID)
		default:
		}
	}
	link.notifyFullSizeWaiters(&gmproto.Message{ConversationID: "conversation", MessageID: "message", MessageInfo: []*gmproto.MessageInfo{info("sibling", ""), info("exact", "action")}})
	select {
	case got := <-ch:
		if got.mediaID != "exact" {
			t.Fatalf("got %q, want exact", got.mediaID)
		}
	case <-time.After(time.Second):
		t.Fatal("no exact match")
	}
}

func TestThumbnailReferenceConversationIsBoundedAndInboundOnly(t *testing.T) {
	key := bytes.Repeat([]byte{1}, 32)
	action := "action"
	_, attachments, ok := projectRcsParts("message", []*gmproto.MessageInfo{{ActionMessageID: &action, Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{ThumbnailMediaID: "thumb", ThumbnailDecryptionKey: key}}}}, "conversation")
	if !ok || len(attachments) != 1 {
		t.Fatalf("ok=%t attachments=%#v", ok, attachments)
	}
	var ref rcsMediaReference
	if err := json.Unmarshal([]byte(attachments[0].MediaRef), &ref); err != nil || ref.ConversationID != "conversation" {
		t.Fatalf("ref=%#v err=%v", ref, err)
	}
	ref.ThumbnailOnly, ref.MessageID, ref.ActionMessageID = false, "", ""
	if validOutboundRcsMedia(&ref) {
		t.Fatal("outbound reference accepted conversation ID")
	}
	ref.ConversationID = strings.Repeat("x", maxOpaqueIDBytes+1)
	if validNativeMedia(&ref) {
		t.Fatal("oversized conversation ID accepted")
	}
}

func TestDownloadRcsMediaCorrelatesFullSizeEvent(t *testing.T) {
	for _, tc := range []struct {
		name      string
		exact     bool
		wantMedia string
	}{
		{"exact after idless sibling", true, "exact"},
		{"ambiguous idless siblings", false, "thumb"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			key := bytes.Repeat([]byte{3}, 32)
			link := &Link{runCtx: context.Background()}
			link.getFullSizeImage = func(_ context.Context, _, _ string) (*gmproto.GetFullSizeImageResponse, error) {
				firstAction, secondAction := "", ""
				if tc.exact {
					secondAction = "action"
				}
				link.notifyFullSizeWaiters(&gmproto.Message{ConversationID: "conversation", MessageID: "message", MessageInfo: []*gmproto.MessageInfo{
					{ActionMessageID: &firstAction, Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{MediaID: "sibling", DecryptionKey: key, MimeType: "image/jpeg", MediaName: "a"}}},
					{ActionMessageID: &secondAction, Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{MediaID: "exact", DecryptionKey: key, MimeType: "image/jpeg", MediaName: "a"}}},
				}})
				return nil, errors.New("rpc response unavailable")
			}
			var downloaded string
			link.downloadMedia = func(_ context.Context, id string, _ []byte) (io.ReadCloser, error) {
				downloaded = id
				return io.NopCloser(strings.NewReader("media")), nil
			}
			ref, _ := json.Marshal(rcsMediaReference{MediaID: "thumb", Key: key, MIME: "image/jpeg", Size: 5, Name: "a", ThumbnailOnly: true, MessageID: "message", ActionMessageID: "action", ConversationID: "conversation"})
			req, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(ref), DestPath: filepath.Join(t.TempDir(), "out"), MaxBytes: rcsMediaMaxBytes})
			if result := link.DownloadRcsMedia(string(req)); result != `{"code":"ok","size":5}` || downloaded != tc.wantMedia {
				t.Fatalf("result=%s downloaded=%q want=%q", result, downloaded, tc.wantMedia)
			}
		})
	}
}

func TestDownloadRcsMediaFullEventIdentityAndMetadata(t *testing.T) {
	for _, tc := range []struct {
		name            string
		extra           string
		action          string
		mime, nameValue string
		want            string
	}{
		{"skeleton sibling", "skeleton", "", "image/jpeg", "a", "thumb"},
		{"thumbnail sibling", "thumbnail", "", "image/jpeg", "a", "thumb"},
		{"sole idless", "", "", "image/jpeg", "a", "full"},
		{"different mime", "", "action", "image/png", "a", "thumb"},
		{"different name", "", "action", "image/jpeg", "b", "thumb"},
		{"matching metadata", "", "action", "image/jpeg", "a", "full"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			key := bytes.Repeat([]byte{3}, 32)
			link := &Link{runCtx: context.Background()}
			link.getFullSizeImage = func(_ context.Context, _, _ string) (*gmproto.GetFullSizeImageResponse, error) {
				infos := []*gmproto.MessageInfo{}
				if tc.extra != "" {
					action := "action"
					media := &gmproto.MediaContent{}
					if tc.extra == "thumbnail" {
						media.ThumbnailMediaID, media.ThumbnailDecryptionKey = "thumb", key
					}
					infos = append(infos, &gmproto.MessageInfo{ActionMessageID: &action, Data: &gmproto.MessageInfo_MediaContent{MediaContent: media}})
				}
				action := tc.action
				infos = append(infos, &gmproto.MessageInfo{ActionMessageID: &action, Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{MediaID: "full", DecryptionKey: key, MimeType: tc.mime, MediaName: tc.nameValue}}})
				link.notifyFullSizeWaiters(&gmproto.Message{ConversationID: "conversation", MessageID: "message", MessageInfo: infos})
				return nil, errors.New("rpc response unavailable")
			}
			var downloaded string
			link.downloadMedia = func(_ context.Context, id string, _ []byte) (io.ReadCloser, error) {
				downloaded = id
				return io.NopCloser(strings.NewReader("media")), nil
			}
			ref, _ := json.Marshal(rcsMediaReference{MediaID: "thumb", Key: key, MIME: "image/jpeg", Size: 5, Name: "a", ThumbnailOnly: true, MessageID: "message", ActionMessageID: "action", ConversationID: "conversation"})
			req, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(ref), DestPath: filepath.Join(t.TempDir(), "out"), MaxBytes: rcsMediaMaxBytes})
			if result := link.DownloadRcsMedia(string(req)); result != `{"code":"ok","size":5}` || downloaded != tc.want {
				t.Fatalf("result=%s downloaded=%q want=%q", result, downloaded, tc.want)
			}
		})
	}
}

func TestDownloadRcsMediaRetriesExpiredFullSize(t *testing.T) {
	for _, status := range []int{http.StatusNotFound, http.StatusGone, http.StatusUnauthorized} {
		t.Run(fmt.Sprint(status), func(t *testing.T) {
			link := &Link{runCtx: context.Background()}
			key := bytes.Repeat([]byte{3}, 32)
			link.getFullSizeImage = func(_ context.Context, _, _ string) (*gmproto.GetFullSizeImageResponse, error) {
				action := "action"
				link.notifyFullSizeWaiters(&gmproto.Message{ConversationID: "conversation", MessageID: "message", MessageInfo: []*gmproto.MessageInfo{{ActionMessageID: &action, Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{MediaID: "full", DecryptionKey: key, MimeType: "image/jpeg", MediaName: "a"}}}}})
				return &gmproto.GetFullSizeImageResponse{}, nil
			}
			var ids []string
			link.downloadMedia = func(_ context.Context, id string, _ []byte) (io.ReadCloser, error) {
				ids = append(ids, id)
				if id == "full" {
					return nil, events.HTTPError{Resp: &http.Response{StatusCode: status}}
				}
				return io.NopCloser(strings.NewReader("thumb")), nil
			}
			ref, _ := json.Marshal(rcsMediaReference{MediaID: "thumb", Key: key, MIME: "image/jpeg", Size: 5, Name: "a", ThumbnailOnly: true, MessageID: "message", ActionMessageID: "action", ConversationID: "conversation"})
			req, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(ref), DestPath: filepath.Join(t.TempDir(), "out"), MaxBytes: rcsMediaMaxBytes})
			result := link.DownloadRcsMedia(string(req))
			if status == http.StatusUnauthorized {
				if result != `{"code":"unauthorized"}` || len(ids) != 1 {
					t.Fatalf("result=%s ids=%v", result, ids)
				}
			} else if result != `{"code":"ok","size":5}` || len(ids) != 2 || ids[0] != "full" || ids[1] != "thumb" {
				t.Fatalf("result=%s ids=%v", result, ids)
			}
		})
	}
}

func TestProjectRcsPartsMIMEAndNameFallbacks(t *testing.T) {
	key := bytes.Repeat([]byte{2}, 32)
	t.Run("format fallback and synthesized name", func(t *testing.T) {
		body, attachments, ok := projectRcsParts("msg-format", []*gmproto.MessageInfo{
			{Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{
				Format:        gmproto.MediaFormats_IMAGE_PNG,
				MediaID:       "full-png",
				DecryptionKey: key,
				Size:          1234,
			}}},
		}, "")
		if !ok || body != "" || len(attachments) != 1 {
			t.Fatalf("ok=%t body=%q attachments=%#v", ok, body, attachments)
		}
		if attachments[0].MIME != "image/png" || attachments[0].Name != "attachment.png" || attachments[0].Size != 1234 || attachments[0].TooLarge {
			t.Fatalf("attachment=%#v", attachments[0])
		}
		var ref rcsMediaReference
		if err := json.Unmarshal([]byte(attachments[0].MediaRef), &ref); err != nil {
			t.Fatalf("unmarshal ref: %v", err)
		}
		if ref.MediaID != "full-png" || !bytes.Equal(ref.Key, key) || ref.MIME != "image/png" || ref.Name != "attachment.png" || ref.Size != 1234 || ref.ThumbnailOnly || ref.MessageID != "" || ref.ActionMessageID != "" {
			t.Fatalf("ref=%#v", ref)
		}
	})

	t.Run("unknown format falls back to octet-stream and bin", func(t *testing.T) {
		_, attachments, ok := projectRcsParts("msg-bin", []*gmproto.MessageInfo{
			{Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{
				MediaID:       "full-bin",
				DecryptionKey: key,
				Size:          0,
			}}},
		}, "")
		if !ok || len(attachments) != 1 {
			t.Fatalf("ok=%t attachments=%#v", ok, attachments)
		}
		if attachments[0].MIME != "application/octet-stream" || attachments[0].Name != "attachment.bin" || attachments[0].Size != 1 {
			t.Fatalf("attachment=%#v", attachments[0])
		}
	})
}

func TestProjectRcsPartsThumbnailFallbackAndSkeleton(t *testing.T) {
	thumbKey := bytes.Repeat([]byte{3}, 32)
	actionID := "action-91043"

	t.Run("thumbnail only emits metadata for GetFullSizeImage", func(t *testing.T) {
		body, attachments, ok := projectRcsParts("msg-91043", []*gmproto.MessageInfo{
			{
				ActionMessageID: &actionID,
				Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{
					Format:                 gmproto.MediaFormats_IMAGE_JPEG,
					ThumbnailMediaID:       "thumb-id",
					ThumbnailDecryptionKey: thumbKey,
					Size:                   249864,
				}},
			},
		}, "")
		if !ok || body != "" || len(attachments) != 1 {
			t.Fatalf("ok=%t body=%q attachments=%#v", ok, body, attachments)
		}
		if attachments[0].MIME != "image/jpeg" || attachments[0].Name != "attachment.jpeg" || attachments[0].Size != 249864 || attachments[0].TooLarge {
			t.Fatalf("attachment=%#v", attachments[0])
		}
		var ref rcsMediaReference
		if err := json.Unmarshal([]byte(attachments[0].MediaRef), &ref); err != nil {
			t.Fatalf("unmarshal ref: %v", err)
		}
		if ref.MediaID != "thumb-id" || !bytes.Equal(ref.Key, thumbKey) || !ref.ThumbnailOnly || ref.MessageID != "msg-91043" || ref.ActionMessageID != actionID || ref.Size != 249864 {
			t.Fatalf("ref=%#v", ref)
		}
	})

	t.Run("thumbnail only with zero size clamps to 1", func(t *testing.T) {
		_, attachments, ok := projectRcsParts("msg-zero", []*gmproto.MessageInfo{
			{
				ActionMessageID: &actionID,
				Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{
					MimeType:               "image/png",
					ThumbnailMediaID:       "thumb-zero",
					ThumbnailDecryptionKey: thumbKey,
					Size:                   0,
				}},
			},
		}, "")
		if !ok || len(attachments) != 1 || attachments[0].Size != 1 {
			t.Fatalf("ok=%t attachments=%#v", ok, attachments)
		}
		var ref rcsMediaReference
		if err := json.Unmarshal([]byte(attachments[0].MediaRef), &ref); err != nil {
			t.Fatal(err)
		}
		if ref.Size != 1 || !ref.ThumbnailOnly {
			t.Fatalf("ref=%#v", ref)
		}
	})

	t.Run("skeleton media with caption preserves text", func(t *testing.T) {
		for _, infos := range [][]*gmproto.MessageInfo{
			{
				{Data: &gmproto.MessageInfo_MessageContent{MessageContent: &gmproto.MessageContent{Content: "look at this"}}},
				{Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{Format: gmproto.MediaFormats_IMAGE_JPEG}}},
			},
			{
				{Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{Format: gmproto.MediaFormats_IMAGE_JPEG}}},
				{Data: &gmproto.MessageInfo_MessageContent{MessageContent: &gmproto.MessageContent{Content: "look at this"}}},
			},
		} {
			body, attachments, ok := projectRcsParts("msg-skeleton", infos, "")
			if !ok || body != "look at this" || attachments != nil {
				t.Fatalf("ok=%t body=%q attachments=%#v", ok, body, attachments)
			}
		}
	})

	t.Run("skeleton media without text is skipped", func(t *testing.T) {
		body, attachments, ok := projectRcsParts("msg-empty", []*gmproto.MessageInfo{
			{Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{Format: gmproto.MediaFormats_IMAGE_JPEG, Size: 500}}},
		}, "")
		if ok || body != "" || attachments != nil {
			t.Fatalf("ok=%t body=%q attachments=%#v", ok, body, attachments)
		}
	})
}

func TestValidatedPayloadStrictXORAndMediaFormat(t *testing.T) {
	conversation := &gmproto.Conversation{ConversationID: "conversation", Type: gmproto.ConversationType_RCS, Status: gmproto.ConversationStatus_ACTIVE, SendMode: gmproto.ConversationSendMode_SEND_MODE_AUTO, DefaultOutgoingID: "self", Participants: []*gmproto.Participant{{IsVisible: true, IsMe: true}, {IsVisible: true, ID: &gmproto.SmallInfo{Number: "peer"}}}}
	settings := &gmproto.Settings{SIMCards: []*gmproto.SIMCard{{SIMParticipant: &gmproto.SIMParticipant{ID: "self"}, RCSChats: &gmproto.RCSChats{Enabled: true}, SIMData: &gmproto.SIMData{SIMPayload: &gmproto.SIMPayload{}}}}}
	key := bytes.Repeat([]byte{1}, 32)

	// Media-only succeeds with a single MediaContent part and populated Format.
	for _, tc := range []struct {
		mime   string
		format gmproto.MediaFormats
	}{
		{"image/jpeg", gmproto.MediaFormats_IMAGE_JPEG},
		{"image/png", gmproto.MediaFormats_IMAGE_PNG},
		{"image/webp", gmproto.MediaFormats_IMAGE_UNSPECIFIED},
		{"video/mp4", gmproto.MediaFormats_VIDEO_MP4},
		{"application/pdf", gmproto.MediaFormats_APP_PDF},
	} {
		media := &rcsMediaReference{MediaID: "media", Key: key, MIME: tc.mime, Size: 1, Name: "file.bin"}
		payload, code := validatedPayload(conversation, settings, rcsSendRequest{TmpID: "tmp", GoogleConversationID: "conversation", Media: media}, false)
		if code != "" || payload == nil || !payload.GetForceRCS() {
			t.Fatalf("mime=%q payload=%#v code=%q", tc.mime, payload, code)
		}
		infos := payload.GetMessagePayload().GetMessageInfo()
		if len(infos) != 1 || infos[0].GetMessageContent() != nil || infos[0].GetMediaContent() == nil {
			t.Fatalf("mime=%q infos=%#v", tc.mime, infos)
		}
		if got := infos[0].GetMediaContent(); got.GetMediaID() != media.MediaID || got.GetFormat() != tc.format {
			t.Fatalf("mime=%q format=%v want=%v media=%#v", tc.mime, got.GetFormat(), tc.format, got)
		}
	}

	// Text-only succeeds with a single MessageContent part.
	textPayload, code := validatedPayload(conversation, settings, rcsSendRequest{TmpID: "tmp", GoogleConversationID: "conversation", Content: "caption"}, false)
	if code != "" || textPayload == nil || textPayload.GetForceRCS() {
		t.Fatalf("text payload=%#v code=%q", textPayload, code)
	}
	if infos := textPayload.GetMessagePayload().GetMessageInfo(); len(infos) != 1 || infos[0].GetMessageContent().GetContent() != "caption" || infos[0].GetMediaContent() != nil {
		t.Fatalf("text infos=%#v", infos)
	}

	// Combined text + media is rejected (strict XOR).
	media := &rcsMediaReference{MediaID: "media", Key: key, MIME: "image/jpeg", Size: 1, Name: "photo.jpg"}
	if payload, code := validatedPayload(conversation, settings, rcsSendRequest{TmpID: "tmp", GoogleConversationID: "conversation", Content: "caption", Media: media}, false); payload != nil || code != "invalid_media" {
		t.Fatalf("combined text+media = (%#v, %q), want (nil, invalid_media)", payload, code)
	}

	// Neither text nor media is rejected.
	if payload, code := validatedPayload(conversation, settings, rcsSendRequest{TmpID: "tmp", GoogleConversationID: "conversation"}, false); payload != nil || code != "invalid_media" {
		t.Fatalf("empty = (%#v, %q), want (nil, invalid_media)", payload, code)
	}
}

func TestDownloadRcsMediaFullSizeUpgradeViaLiveEvent(t *testing.T) {
	thumbKey := bytes.Repeat([]byte{4}, 32)
	fullKey := bytes.Repeat([]byte{5}, 32)
	actionID := "action-1"

	for _, tc := range []struct {
		name           string
		incomingAction string
	}{
		{"matching action id", actionID},
		{"empty action id fallback", ""},
	} {
		t.Run(tc.name, func(t *testing.T) {
			synctest.Test(t, func(t *testing.T) {
				link := &Link{
					runCtx:     context.Background(),
					generation: 7,
					changes:    make(chan any, 16),
				}
				rpcCalled := make(chan struct{})
				eventDone := make(chan struct{})
				stopEvent := make(chan struct{})
				link.getFullSizeImage = func(ctx context.Context, messageID, actionMessageID string) (*gmproto.GetFullSizeImageResponse, error) {
					if messageID != "msg-1" || actionMessageID != actionID {
						t.Errorf("unexpected GetFullSizeImage args: %q, %q", messageID, actionMessageID)
					}
					close(rpcCalled)
					return &gmproto.GetFullSizeImageResponse{}, nil
				}
				go func() {
					defer close(eventDone)
					select {
					case <-rpcCalled:
					case <-stopEvent:
						return
					}
					// Wait for the RPC to release its lock without blocking synctest's bubble
					// if a regression holds rpcMu while waiting for the full-size event.
					deadline := time.Now().Add(rcsFullSizeImageWaitTimeout / 2)
					for !link.rpcMu.TryLock() {
						if !time.Now().Before(deadline) {
							t.Errorf("GetFullSizeImage held rpcMu while waiting for full-size event")
							return
						}
						select {
						case <-stopEvent:
							return
						case <-time.After(10 * time.Millisecond):
						}
					}
					link.rpcMu.Unlock()
					info := &gmproto.MessageInfo{
						Data: &gmproto.MessageInfo_MediaContent{MediaContent: &gmproto.MediaContent{
							MediaID:       "full-id",
							DecryptionKey: fullKey,
							MimeType:      "image/jpeg",
							Size:          12,
						}},
					}
					if tc.incomingAction != "" {
						aid := tc.incomingAction
						info.ActionMessageID = &aid
					}
					link.queueEventFor(7, &libgm.WrappedMessage{Message: &gmproto.Message{
						MessageID:   "msg-1",
						MessageInfo: []*gmproto.MessageInfo{info},
					}})
				}()
				var gotID string
				var gotKey []byte
				link.downloadMedia = func(_ context.Context, mediaID string, key []byte) (io.ReadCloser, error) {
					gotID = mediaID
					gotKey = append([]byte(nil), key...)
					return io.NopCloser(bytes.NewReader([]byte("fullsize-img"))), nil
				}

				dest := filepath.Join(t.TempDir(), "out.jpg")
				mediaRef, _ := json.Marshal(rcsMediaReference{
					MediaID:         "thumb-id",
					Key:             thumbKey,
					MIME:            "image/jpeg",
					Size:            249864,
					Name:            "attachment.jpeg",
					ThumbnailOnly:   true,
					MessageID:       "msg-1",
					ActionMessageID: actionID,
				})
				req, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(mediaRef), DestPath: dest, MaxBytes: rcsMediaMaxBytes})
				result := link.DownloadRcsMedia(string(req))
				close(stopEvent)
				<-eventDone
				if result != `{"code":"ok","size":12}` {
					t.Fatalf("result=%s", result)
				}
				if gotID != "full-id" || !bytes.Equal(gotKey, fullKey) {
					t.Fatalf("downloaded (%q, %x), want (full-id, %x)", gotID, gotKey, fullKey)
				}
				if data, err := os.ReadFile(dest); err != nil || string(data) != "fullsize-img" {
					t.Fatalf("file=%q err=%v", data, err)
				}
			})
		})
	}
}

func TestDownloadRcsMediaThumbnailFallbacks(t *testing.T) {
	thumbKey := bytes.Repeat([]byte{6}, 32)

	t.Run("wait timeout falls back to thumbnail", func(t *testing.T) {
		synctest.Test(t, func(t *testing.T) {
			prev := rcsFullSizeImageWaitTimeout
			rcsFullSizeImageWaitTimeout = 20 * time.Millisecond
			t.Cleanup(func() { rcsFullSizeImageWaitTimeout = prev })

			link := &Link{runCtx: context.Background()}
			var rpcCount atomic.Int32
			link.getFullSizeImage = func(_ context.Context, _, _ string) (*gmproto.GetFullSizeImageResponse, error) {
				rpcCount.Add(1)
				return &gmproto.GetFullSizeImageResponse{}, nil
			}
			var downloadedID string
			link.downloadMedia = func(_ context.Context, mediaID string, _ []byte) (io.ReadCloser, error) {
				downloadedID = mediaID
				return io.NopCloser(bytes.NewReader([]byte("thumb-bytes"))), nil
			}

			dest := filepath.Join(t.TempDir(), "thumb.jpg")
			mediaRef, _ := json.Marshal(rcsMediaReference{
				MediaID:         "thumb-id",
				Key:             thumbKey,
				MIME:            "image/jpeg",
				Size:            249864,
				Name:            "attachment.jpeg",
				ThumbnailOnly:   true,
				MessageID:       "msg-timeout",
				ActionMessageID: "act-timeout",
			})
			req, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(mediaRef), DestPath: dest, MaxBytes: rcsMediaMaxBytes})
			if result := link.DownloadRcsMedia(string(req)); result != `{"code":"ok","size":11}` {
				t.Fatalf("result=%s", result)
			}
			if rpcCount.Load() != 1 || downloadedID != "thumb-id" {
				t.Fatalf("rpcCount=%d downloadedID=%q", rpcCount.Load(), downloadedID)
			}
		})
	})

	t.Run("rpc error falls back to thumbnail", func(t *testing.T) {
		link := &Link{runCtx: context.Background()}
		var rpcCalls [][2]string
		link.getFullSizeImage = func(_ context.Context, messageID, actionID string) (*gmproto.GetFullSizeImageResponse, error) {
			rpcCalls = append(rpcCalls, [2]string{messageID, actionID})
			return nil, errors.New("rpc_failed")
		}
		var downloadedID string
		link.downloadMedia = func(_ context.Context, mediaID string, _ []byte) (io.ReadCloser, error) {
			downloadedID = mediaID
			return io.NopCloser(bytes.NewReader([]byte("thumb-fallback"))), nil
		}

		dest := filepath.Join(t.TempDir(), "thumb-err.jpg")
		mediaRef, _ := json.Marshal(rcsMediaReference{
			MediaID:         "thumb-id",
			Key:             thumbKey,
			MIME:            "image/jpeg",
			Size:            249864,
			Name:            "attachment.jpeg",
			ThumbnailOnly:   true,
			MessageID:       "msg-err",
			ActionMessageID: "act-err",
		})
		req, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(mediaRef), DestPath: dest, MaxBytes: rcsMediaMaxBytes})
		if result := link.DownloadRcsMedia(string(req)); result != `{"code":"ok","size":14}` {
			t.Fatalf("result=%s", result)
		}
		if downloadedID != "thumb-id" {
			t.Fatalf("downloadedID=%q", downloadedID)
		}
		if len(rpcCalls) != 1 || rpcCalls[0] != [2]string{"msg-err", "act-err"} {
			t.Fatalf("full-size RPC calls=%v", rpcCalls)
		}
	})
}

func TestDownloadRcsMediaSizeBounds(t *testing.T) {
	key := bytes.Repeat([]byte{7}, 32)

	t.Run("accepts actual length differing from declared size within max_bytes", func(t *testing.T) {
		link := &Link{runCtx: context.Background()}
		link.downloadMedia = func(_ context.Context, _ string, _ []byte) (io.ReadCloser, error) {
			return io.NopCloser(bytes.NewReader([]byte("shorter"))), nil
		}
		dest := filepath.Join(t.TempDir(), "short.jpg")
		mediaRef, _ := json.Marshal(rcsMediaReference{MediaID: "id", Key: key, MIME: "image/jpeg", Size: 249864, Name: "a.jpg"})
		req, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(mediaRef), DestPath: dest, MaxBytes: rcsMediaMaxBytes})
		if result := link.DownloadRcsMedia(string(req)); result != `{"code":"ok","size":7}` {
			t.Fatalf("result=%s", result)
		}
	})

	t.Run("thumbnail ignores pre-download media.Size exceeding max_bytes when actual fits", func(t *testing.T) {
		link := &Link{runCtx: context.Background()}
		link.downloadMedia = func(_ context.Context, _ string, _ []byte) (io.ReadCloser, error) {
			return io.NopCloser(bytes.NewReader([]byte("tiny"))), nil
		}
		dest := filepath.Join(t.TempDir(), "tiny.jpg")
		mediaRef, _ := json.Marshal(rcsMediaReference{MediaID: "id", Key: key, MIME: "image/jpeg", Size: 500, Name: "a.jpg", ThumbnailOnly: true})
		req, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(mediaRef), DestPath: dest, MaxBytes: 10})
		if result := link.DownloadRcsMedia(string(req)); result != `{"code":"ok","size":4}` {
			t.Fatalf("result=%s", result)
		}
	})

	t.Run("rejects written exceeding max_bytes", func(t *testing.T) {
		link := &Link{runCtx: context.Background()}
		link.downloadMedia = func(_ context.Context, _ string, _ []byte) (io.ReadCloser, error) {
			return io.NopCloser(bytes.NewReader([]byte("12345678901"))), nil
		}
		dest := filepath.Join(t.TempDir(), "big.jpg")
		mediaRef, _ := json.Marshal(rcsMediaReference{MediaID: "id", Key: key, MIME: "image/jpeg", Size: 5, Name: "a.jpg"})
		req, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(mediaRef), DestPath: dest, MaxBytes: 10})
		if result := link.DownloadRcsMedia(string(req)); result != `{"code":"too_large"}` {
			t.Fatalf("result=%s", result)
		}
		assertNoMediaDownloadFiles(t, dest)
	})

	t.Run("rejects empty download with failed", func(t *testing.T) {
		link := &Link{runCtx: context.Background()}
		link.downloadMedia = func(_ context.Context, _ string, _ []byte) (io.ReadCloser, error) {
			return io.NopCloser(bytes.NewReader(nil)), nil
		}
		dest := filepath.Join(t.TempDir(), "empty.jpg")
		mediaRef, _ := json.Marshal(rcsMediaReference{MediaID: "id", Key: key, MIME: "image/jpeg", Size: 5, Name: "a.jpg"})
		req, _ := json.Marshal(rcsMediaDownloadRequest{MediaRef: string(mediaRef), DestPath: dest, MaxBytes: 10})
		if result := link.DownloadRcsMedia(string(req)); result != `{"code":"failed"}` {
			t.Fatalf("result=%s", result)
		}
		assertNoMediaDownloadFiles(t, dest)
	})
}

func assertNoMediaDownloadFiles(t *testing.T, dest string) {
	t.Helper()
	if _, err := os.Stat(dest); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("destination exists or stat failed: %v", err)
	}
	entries, err := os.ReadDir(filepath.Dir(dest))
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) != 0 {
		t.Fatalf("unexpected files after failed transfer: %v", entries)
	}
}
