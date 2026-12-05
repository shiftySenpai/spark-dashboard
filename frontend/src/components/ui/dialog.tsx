import { Dialog as DialogPrimitive } from "@base-ui/react/dialog"

import { cn } from "@/lib/utils"

function Dialog({ ...props }: DialogPrimitive.Root.Props) {
  return <DialogPrimitive.Root data-slot="dialog" {...props} />
}

function DialogTrigger({ ...props }: DialogPrimitive.Trigger.Props) {
  return <DialogPrimitive.Trigger data-slot="dialog-trigger" {...props} />
}

function DialogPortal({ ...props }: DialogPrimitive.Portal.Props) {
  return <DialogPrimitive.Portal data-slot="dialog-portal" {...props} />
}

function DialogClose({ ...props }: DialogPrimitive.Close.Props) {
  return <DialogPrimitive.Close data-slot="dialog-close" {...props} />
}

function DialogOverlay({
  className,
  ...props
}: DialogPrimitive.Backdrop.Props) {
  return (
    <DialogPrimitive.Backdrop
      data-slot="dialog-overlay"
      className={cn(
        "fixed inset-0 z-50 bg-black/60 backdrop-blur-[2px] data-open:animate-in data-closed:animate-out data-closed:fade-out-0 data-open:fade-in-0",
        className
      )}
      {...props}
    />
  )
}
function DialogContent({
  className,
  children,
  ...props
}: DialogPrimitive.Popup.Props) {
  return (
    <DialogPortal>
      {/* The backdrop belongs in the same portal as the popup, and it is the
          popup's sibling rather than its child: nested inside, it would dim the
          dialog it is supposed to sit behind. Outside-click dismissal is the
          Root's own behaviour — this is the visual half, plus the scroll trap
          an operator expects from a panel this tall. */}
      <DialogOverlay />
      <DialogPrimitive.Popup
        data-slot="dialog-content"
        className={cn(
          // `max-h` keeps a long pane (four engines with a key field each)
          // inside the window; the scroll lives on the body div below rather
          // than here, because a popup that is its own scroller scrolls its
          // absolutely-positioned close button away with the content, and a
          // scrolled pane then has no visible X.
          'fixed top-1/2 left-1/2 z-50 flex max-h-[86vh] w-full max-w-lg -translate-x-1/2 -translate-y-1/2 flex-col overflow-hidden rounded-lg border border-white/10 bg-[#101013] shadow-xl outline-none',
          className
        )}
        {...props}
      >
        <div className="min-h-0 flex-1 overflow-y-auto p-5">{children}</div>
        <DialogClose
          aria-label="Close"
          // Above the sticky header (z-10), which otherwise sits over this corner
          // and eats the click: the X looked reachable and did nothing.
          className="absolute top-3.5 right-3.5 z-20 rounded-md p-1.5 text-zinc-500 outline-none transition-colors hover:bg-white/[0.07] hover:text-zinc-100 focus-visible:ring-1 focus-visible:ring-white/30"
        >
          {/* Drawn here rather than pulled from an icon package: two strokes is
              the whole mark, and a dependency for it would be the larger diff. */}
          <svg
            viewBox="0 0 20 20"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinecap="round"
            aria-hidden="true"
            className="h-4 w-4"
          >
            <path d="M5 5l10 10M15 5L5 15" />
          </svg>
        </DialogClose>
      </DialogPrimitive.Popup>
    </DialogPortal>
  )
}

function DialogHeader({ className, ...props }: React.HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      data-slot="dialog-header"
      // Sticky, because the body div is the scroll container: the title has to
      // stay reachable however far a pane scrolls (the X outlives the scroll by
      // living on the popup itself).
      className={cn(
        'sticky top-0 z-10 -mx-1 mb-4 flex flex-col gap-1 bg-[#101013] px-1 pb-2 pt-0.5 pr-9',
        className
      )}
      {...props}
    />
  )
}

function DialogTitle({ className, ...props }: DialogPrimitive.Title.Props) {
  return (
    <DialogPrimitive.Title
      data-slot="dialog-title"
      className={cn("text-base font-semibold text-zinc-100", className)}
      {...props}
    />
  )
}

function DialogDescription({
  className,
  ...props
}: DialogPrimitive.Description.Props) {
  return (
    <DialogPrimitive.Description
      data-slot="dialog-description"
      className={cn("text-sm text-zinc-400", className)}
      {...props}
    />
  )
}

export {
  Dialog,
  DialogTrigger,
  DialogPortal,
  DialogClose,
  DialogOverlay,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
}
