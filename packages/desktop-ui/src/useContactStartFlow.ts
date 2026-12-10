import { useRef, useState } from "react";
import type { OmniContactNumber, OmniSearchProps } from "./OmniSearch";
import type { ContactHit } from "./OmniSearchHelpers";

type ContactStartFlowOptions = Pick<OmniSearchProps, "resolveContactNumbers" | "onStartConversation"> & {
  onConversationStarted(): void;
  onChooserOpened(): void;
};

export function useContactStartFlow({ resolveContactNumbers, onStartConversation, onConversationStarted, onChooserOpened }: ContactStartFlowOptions) {
  const recipientAbortRef = useRef<AbortController | null>(null);
  const recipientSequenceRef = useRef(0);
  const recipientPendingRef = useRef(false);
  const chooserRef = useRef<OmniContactNumber[] | null>(null);
  const [chooser, setChooser] = useState<OmniContactNumber[] | null>(null);
  const [recipientPending, setRecipientPending] = useState(false);
  const [recipientError, setRecipientError] = useState<string | null>(null);
  const [retryAddress, setRetryAddress] = useState<string | null>(null);
  const [retryContact, setRetryContact] = useState<ContactHit | null>(null);
  const [chooserContact, setChooserContact] = useState<ContactHit | null>(null);
  chooserRef.current = chooser;

  const abortPendingStart = () => {
    recipientAbortRef.current?.abort();
    recipientAbortRef.current = null;
    recipientSequenceRef.current += 1;
  };
  const cancelPendingStart = () => {
    abortPendingStart();
    recipientPendingRef.current = false;
    setRecipientPending(false);
  };
  const clearChooser = () => {
    setChooser(null);
    setChooserContact(null);
  };
  const resetContactFlow = () => {
    clearChooser();
    setRecipientPending(false);
    setRecipientError(null);
    setRetryAddress(null);
    setRetryContact(null);
  };
  const resetRecipientPending = () => { recipientPendingRef.current = false; };
  const abortCleanup = () => recipientAbortRef.current?.abort();
  const startConversation = (address: string) => {
    if (!onStartConversation || recipientPendingRef.current) return;
    recipientAbortRef.current?.abort();
    const controller = new AbortController();
    const sequence = ++recipientSequenceRef.current;
    recipientAbortRef.current = controller;
    recipientPendingRef.current = true;
    setRecipientPending(true);
    setRecipientError(null);
    setRetryAddress(null);
    setRetryContact(null);
    void onStartConversation(address, controller.signal).then((outcome) => {
      if (controller.signal.aborted || sequence !== recipientSequenceRef.current) return;
      if (outcome === true || outcome === "deferred") onConversationStarted();
    }).catch(() => {
      if (controller.signal.aborted || sequence !== recipientSequenceRef.current) return;
      setRecipientError("Could not start the conversation.");
      setRetryAddress(address);
    }).finally(() => {
      if (sequence === recipientSequenceRef.current) { recipientPendingRef.current = false; setRecipientPending(false); }
    });
  };
  const startContactConversation = (hit: ContactHit) => {
    if (!resolveContactNumbers || !onStartConversation || recipientPendingRef.current) return;
    recipientAbortRef.current?.abort();
    const controller = new AbortController();
    const sequence = ++recipientSequenceRef.current;
    recipientAbortRef.current = controller;
    recipientPendingRef.current = true;
    setRecipientPending(true);
    setRecipientError(null);
    setRetryAddress(null);
    setRetryContact(null);
    void resolveContactNumbers(hit, controller.signal).then((numbers) => {
      if (controller.signal.aborted || sequence !== recipientSequenceRef.current) return;
      const uniqueNumbers = Array.from(new Map(numbers.filter((number) => number.address.trim()).map((number) => [number.address, number])).values());
      if (!uniqueNumbers.length) {
        setRecipientError("This contact has no phone numbers.");
        return;
      }
      if (uniqueNumbers.length === 1) {
        recipientPendingRef.current = false;
        startConversation(uniqueNumbers[0].address);
      }
      else {
        setChooser(uniqueNumbers);
        setChooserContact(hit);
        onChooserOpened();
      }
    }).catch((failure: unknown) => {
      if (controller.signal.aborted || sequence !== recipientSequenceRef.current) return;
      const code = typeof failure === "object" && failure !== null && "code" in failure ? failure.code : undefined;
      setRecipientError(code === "contact-unavailable" ? "This contact is no longer available." : code === "contact-oversized" ? "This contact book is too large to search." : "Could not load contact phone numbers.");
      setRetryContact(hit);
    }).finally(() => {
      if (sequence === recipientSequenceRef.current) { recipientPendingRef.current = false; setRecipientPending(false); }
    });
  };
  return { chooser, chooserRef, chooserContact, recipientPending, recipientError, retryAddress, retryContact, abortPendingStart, abortCleanup, cancelPendingStart, clearChooser, resetContactFlow, resetRecipientPending, startConversation, startContactConversation };
}
