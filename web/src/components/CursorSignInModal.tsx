import HostSignInModal from './HostSignInModal'

export default function CursorSignInModal({ onClose }: { onClose: () => void }) {
  return <HostSignInModal providerId="cursor" displayName="Cursor" onClose={onClose} />
}
