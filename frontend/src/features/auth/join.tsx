import { Link, useParams } from "@tanstack/react-router";
import { type ChangeEvent, type FormEvent, useEffect, useId, useRef, useState } from "react";
import type { InviteRefusal } from "../../gen/InviteRefusal.ts";
import type { JoinPage as JoinPageData } from "../../gen/JoinPage.ts";
import {
  auth,
  inlineSignedOutBoot,
  type JoinNext,
  type JoinTarget,
  type SignedOutBootData,
} from "../../sync/auth.ts";
import { Button, Spinner } from "../../ui/button.tsx";
import { Icon, type IconName } from "../../ui/icons/icon.tsx";
import { TextField } from "../../ui/text-field.tsx";
import {
  AuthHeader,
  AuthHelp,
  AuthScreen,
  refusalMessage,
  type SignedOutFlash,
  TranslateButton,
  useDocumentTitle,
  useFollowNext,
  useRestoredFromCache,
  useSignedOutBoot,
} from "./auth-parts.tsx";
import { EMAIL_TRANSLATIONS, NAME_TRANSLATIONS, PASSWORD_TRANSLATIONS } from "./translations.ts";

/** `/app/join/:joinCode`: joining with the workspace's join code. */
export function JoinCodeRoute() {
  const { joinCode } = useParams({ from: "/join/$joinCode" });

  return <JoinPage key={joinCode} target={{ via: "code", code: joinCode }} />;
}

/** `/app/invite/:token`: joining with a workspace invite. */
export function InviteRoute() {
  const { token } = useParams({ from: "/invite/$token" });

  return <JoinPage key={token} target={{ via: "invite", token }} />;
}

type Load =
  | { readonly status: "loading" }
  | { readonly status: "failed"; readonly message: string }
  | { readonly status: "notFound" }
  | { readonly status: "ready"; readonly page: JoinPageData };

/**
 * The join page: the workspace's name, logo and description over an avatar, name, email address
 * and password, or why an invite can no longer be used; then sign-in for people who already have
 * an account, and whom to ask for help. Joining signs the new account in and enters the app.
 */
export function JoinPage({ target }: { readonly target: JoinTarget }) {
  const titleId = useId();
  const follow = useFollowNext();
  const { load: bootLoad, flash } = useSignedOutBoot();
  const [load, setLoad] = useState<Load>({ status: "loading" });
  const [inline] = useState(() => inlineSignedOutBoot());
  const asked = useRef(false);

  const answered = (next: JoinNext) => {
    switch (next.kind) {
      case "join":
      case "inviteInvalid":
        setLoad({ status: "ready", page: next });

        return;
      // A wrong join code (the retained page's empty 404), or too many tries at one.
      case "error": {
        const busy = next.fieldErrors.base?.[0];

        setLoad(busy === undefined ? { status: "notFound" } : { status: "failed", message: busy });

        return;
      }

      default:
        // Already signed in: on to the app, as the retained page redirects.
        follow(next);
    }
  };

  const ask = () => {
    setLoad({ status: "loading" });
    auth
      .joinPage(target)
      .then(answered, (error: Error) => setLoad({ status: "failed", message: error.message }));
  };

  // Once per page: development's double effect would ask twice.
  useEffect(() => {
    if (asked.current) return;

    asked.current = true;
    ask();
    // oxlint-disable-next-line react/exhaustive-deps -- keyed on the code or token
  }, []);

  const workspace = load.status === "ready" ? load.page.workspace : inline?.workspace;
  const title = joinTitle(workspace?.name ?? null);
  const boot = bootLoad.status === "ready" ? bootLoad.boot : null;

  useDocumentTitle(title);

  if (load.status === "ready") {
    return load.page.kind === "join" ? (
      <JoinForm target={target} page={load.page} boot={boot} flash={flash} />
    ) : (
      <DeadInvite page={load.page} boot={boot} flash={flash} />
    );
  }

  return (
    <AuthScreen
      labelledBy={titleId}
      splashUrl={workspace?.inviteSplashUrl ?? null}
      busy={load.status === "loading"}
      flash={flash}
      below={
        boot?.helpContact === null || boot === null || load.status === "loading" ? undefined : (
          <AuthHelp contact={boot.helpContact} version={boot.version} />
        )
      }
    >
      <AuthHeader titleId={titleId} title={title} logoUrl={workspace?.logoUrl ?? null}>
        {load.status === "notFound" ? (
          <p className="auth-view-lede" role="alert">
            This join link isn't valid.
          </p>
        ) : null}
      </AuthHeader>
      <PendingBody load={load} retry={ask} />
    </AuthScreen>
  );
}

/** The card's body before there is a form: waiting, a failure to retry, or a wrong code. */
function PendingBody({
  load,
  retry,
}: {
  readonly load: Exclude<Load, { readonly status: "ready" }>;
  readonly retry: () => void;
}) {
  switch (load.status) {
    case "loading":
      return (
        <p className="auth-view-wait" role="status">
          <Spinner />
          One moment…
        </p>
      );

    case "failed":
      return (
        <div className="auth-view-stack" role="alert">
          <p className="auth-view-lede">{load.message}</p>
          <Button variant="primary" size="lg" className="auth-view-wide" onClick={retry}>
            Try again
          </Button>
        </div>
      );

    case "notFound":
      return (
        <>
          <p className="auth-view-note">
            Check the link, or ask a workspace administrator for a new one.
          </p>
          <SignInNote />
        </>
      );
  }
}

/** "Join Harbor", as the retained page's heading. */
function joinTitle(name: string | null): string {
  return name === null ? "Join" : `Join ${name}`;
}

/** Under every state: the way to the SPA's sign-in page. */
function SignInNote() {
  return (
    <p className="auth-view-note">
      Already have an account? <Link to="/session/new">Sign in</Link>
    </p>
  );
}

type Field = "name" | "emailAddress" | "password";

type FieldErrors = Partial<Record<Field, string>>;

const FIELDS: readonly Field[] = ["name", "emailAddress", "password"];

/** What the retained form's `required` and `type="email"` fields ask for, said per field. */
function validate(values: Record<Field, string>, emailValid: boolean): FieldErrors {
  const errors: FieldErrors = {};

  if (values.name.trim() === "") errors.name = "Enter your name.";

  if (values.emailAddress.trim() === "") {
    errors.emailAddress = "Enter your email address.";
  } else if (!emailValid) {
    errors.emailAddress = "Enter an email address like you@example.com.";
  }

  if (values.password === "") errors.password = "Enter a password.";

  return errors;
}

function JoinForm({
  target,
  page,
  boot,
  flash,
}: {
  readonly target: JoinTarget;
  readonly page: Extract<JoinPageData, { kind: "join" }>;
  readonly boot: SignedOutBootData | null;
  readonly flash: SignedOutFlash | null;
}) {
  const titleId = useId();
  const follow = useFollowNext();

  const refs = {
    name: useRef<HTMLInputElement | null>(null),
    emailAddress: useRef<HTMLInputElement | null>(null),
    password: useRef<HTMLInputElement | null>(null),
  };

  const [values, setValues] = useState<Record<Field, string>>({
    name: "",
    emailAddress: "",
    password: "",
  });

  const [avatar, setAvatar] = useState<File | null>(null);
  const [errors, setErrors] = useState<FieldErrors>({});
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState(false);
  const [dead, setDead] = useState<Extract<JoinPageData, { kind: "inviteInvalid" }> | null>(null);

  // Back from the app (or after leaving for sign-in) restores the page as it was left: usable,
  // and sending nothing by itself.
  useRestoredFromCache(() => setBusy(false));

  const refuse = (next: FieldErrors) => {
    setErrors(next);
    setAttempt((count) => count + 1);
    setBusy(false);

    const first = FIELDS.find((field) => next[field] !== undefined);

    if (first !== undefined) refs[first].current?.focus();
  };

  const answered = (next: JoinNext) => {
    switch (next.kind) {
      case "error": {
        const { fieldErrors } = next;
        const named: FieldErrors = {};

        for (const field of FIELDS) {
          const message = fieldErrors[field]?.[0];

          if (message !== undefined) named[field] = message;
        }

        // Anything not about one field (a malformed request, an access gate) goes with the
        // password, which is typed last, as the sign-in page says it.
        if (Object.keys(named).length === 0) named.password = refusalMessage(fieldErrors, "base");

        refuse(named);

        return;
      }

      // The invite died while the form was open (its last use was taken): say so instead.
      case "inviteInvalid":
        setDead(next);

        return;
      case "join":
        setBusy(false);

        return;
      default:
        // Busy stays on while the page leaves, so a second press can't create it twice.
        follow(next);
    }
  };

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();

    if (busy) return;

    const emailValid = refs.emailAddress.current?.validity.typeMismatch !== true;
    const invalid = validate(values, emailValid);

    if (Object.keys(invalid).length > 0) {
      refuse(invalid);

      return;
    }

    setBusy(true);
    auth
      .join(target, values, avatar)
      .then(answered, (failure: Error) => refuse({ password: failure.message }));
  };

  const change = (field: Field) => (event: ChangeEvent<HTMLInputElement>) => {
    const value = event.target.value;

    setValues((current) => ({ ...current, [field]: value }));

    if (errors[field] !== undefined) {
      setErrors((current) => ({ ...current, [field]: undefined }));
    }
  };

  if (dead !== null) {
    return <DeadInvite page={dead} boot={boot} flash={flash} />;
  }

  const { workspace } = page;
  const contact = page.helpContact;

  return (
    <AuthScreen
      labelledBy={titleId}
      splashUrl={page.workspace.inviteSplashUrl}
      flash={flash}
      below={
        contact === null || boot === null ? undefined : (
          <AuthHelp contact={contact} version={boot.version} />
        )
      }
    >
      <AuthHeader titleId={titleId} title={joinTitle(workspace.name)} logoUrl={workspace.logoUrl}>
        {workspace.description === "" ? null : (
          <p className="auth-view-description">{workspace.description}</p>
        )}
        <p className="auth-view-lede">Create your account to start chatting.</p>
      </AuthHeader>

      <form className="auth-view-form" onSubmit={submit} aria-labelledby={titleId} noValidate>
        <AvatarPicker file={avatar} onChange={setAvatar} disabled={busy} />
        <TextField
          ref={refs.name}
          label="Name"
          labelAccessory={<TranslateButton field="Name" translations={NAME_TRANSLATIONS} />}
          name="name"
          required
          autoFocus
          autoComplete="name"
          data-1p-ignore
          value={values.name}
          maxLength={100}
          onChange={change("name")}
          error={errors.name}
          attempt={attempt}
        />
        <TextField
          ref={refs.emailAddress}
          label="Email address"
          labelAccessory={
            <TranslateButton field="Email address" translations={EMAIL_TRANSLATIONS} />
          }
          type="email"
          name="email_address"
          required
          autoComplete="username"
          placeholder="you@example.com"
          value={values.emailAddress}
          onChange={change("emailAddress")}
          error={errors.emailAddress}
          attempt={attempt}
        />
        <TextField
          ref={refs.password}
          label="Password"
          labelAccessory={<TranslateButton field="Password" translations={PASSWORD_TRANSLATIONS} />}
          type="password"
          name="password"
          required
          autoComplete="new-password"
          maxLength={72}
          value={values.password}
          onChange={change("password")}
          error={errors.password}
          attempt={attempt}
        />
        <Button
          type="submit"
          variant="primary"
          size="lg"
          className="auth-view-wide"
          loading={busy}
          loadingLabel="Creating account…"
        >
          Create account
        </Button>
      </form>

      <SignInNote />
    </AuthScreen>
  );
}

/** What each dead invite says: its mark, what happened, and what to do next. */
const REFUSALS: Readonly<
  Record<InviteRefusal, { icon: IconName; title: string; what: string; next: string }>
> = {
  expired: {
    icon: "hourglass",
    title: "This invite has expired",
    what: "Invites last only as long as whoever made them chose.",
    next: "Ask the person who sent it for a fresh link.",
  },
  exhausted: {
    icon: "users",
    title: "This invite is full",
    what: "It was made for a set number of people, and they've all joined.",
    next: "Ask the person who sent it for a new link.",
  },
  revoked: {
    icon: "ban",
    title: "This invite was turned off",
    what: "A workspace administrator revoked it, so it can't be used to join.",
    next: "If you expected to join, ask them for a new invite.",
  },
  unknown: {
    icon: "link",
    title: "We couldn't find this invite",
    what: "The link may be incomplete, or mistyped.",
    next: "Check that you copied the whole link, or ask for a new one.",
  },
};

/**
 * An invite that can't be used (expired, full, revoked or unknown), whether it was dead on arrival
 * or died between showing the form and sending it: the workspace's logo marked with why, what
 * happened, and the next step. With a help contact the next step is a ready email to them.
 */
function DeadInvite({
  page,
  boot,
  flash,
}: {
  readonly page: Extract<JoinPageData, { kind: "inviteInvalid" }>;
  readonly boot: SignedOutBootData | null;
  readonly flash: SignedOutFlash | null;
}) {
  const titleId = useId();
  const contact = page.helpContact;
  const { icon, title, what, next } = REFUSALS[page.refusal];
  const name = page.workspace.name;

  const subject = `A new invite${name === null ? "" : ` to ${name}`}`;

  return (
    <AuthScreen
      labelledBy={titleId}
      splashUrl={page.workspace.inviteSplashUrl}
      flash={flash}
      below={
        contact === null || boot === null ? undefined : (
          <AuthHelp contact={contact} version={boot.version} />
        )
      }
    >
      <header className="auth-view-header">
        <span className="auth-view-invite-mark" data-refusal={page.refusal}>
          {page.workspace.logoUrl === null ? (
            <span className="auth-view-invite-blank" />
          ) : (
            <img
              className="auth-view-logo"
              src={page.workspace.logoUrl}
              alt=""
              width={48}
              height={48}
            />
          )}
          <span className="auth-view-invite-badge" aria-hidden="true">
            <Icon name={icon} size={14} />
          </span>
        </span>
        {name === null ? null : <p className="auth-view-invite-workspace">{name}</p>}
        <h1 id={titleId} className="auth-view-title">
          {title}
        </h1>
        <p className="auth-view-lede" role="alert">
          {what}
        </p>
      </header>
      <div className="auth-view-stack">
        <p className="auth-view-invite-next">{next}</p>
        {contact === null ? null : (
          <a
            className="button auth-view-wide"
            data-variant="primary"
            data-size="lg"
            href={`mailto:${contact.emailAddress}?subject=${encodeURIComponent(subject)}`}
          >
            <Icon name="send" size={16} />
            Email {contact.name}
          </a>
        )}
      </div>
      <SignInNote />
    </AuthScreen>
  );
}

/**
 * The round picture over the form: a person until a file is chosen, then that picture, before
 * anything is uploaded. The file input stays in the tab order under
 * the circle, which shows its focus.
 */
function AvatarPicker({
  file,
  onChange,
  disabled,
}: {
  readonly file: File | null;
  readonly onChange: (file: File | null) => void;
  readonly disabled: boolean;
}) {
  const [preview, setPreview] = useState<string | null>(null);

  useEffect(() => {
    if (file === null) {
      setPreview(null);

      return;
    }

    const url = URL.createObjectURL(file);

    setPreview(url);

    return () => URL.revokeObjectURL(url);
  }, [file]);

  const label = file === null ? "Upload avatar" : "Change avatar";

  return (
    <label className="auth-view-avatar" title={label}>
      {preview === null ? (
        <Icon name="user" size={32} />
      ) : (
        <img className="auth-view-avatar-preview" src={preview} alt="" />
      )}
      <span className="auth-view-avatar-badge" aria-hidden="true">
        <Icon name="camera" size={16} />
      </span>
      <input
        type="file"
        name="avatar"
        accept="image/*"
        className="visually-hidden"
        disabled={disabled}
        onChange={(event) => onChange(event.target.files?.[0] ?? null)}
      />
      <span className="visually-hidden">
        {file === null ? label : `${label}, ${file.name} chosen`}
      </span>
    </label>
  );
}
