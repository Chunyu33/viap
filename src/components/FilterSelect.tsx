import { ChevronDown, Check } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

interface SelectOption<T extends string> {
  value: T;
  label: string;
}

interface FilterSelectProps<T extends string> {
  value: T;
  options: SelectOption<T>[];
  onChange: (value: T) => void;
  className?: string;
  menuClassName?: string;
  /** 卸载等不可变更状态下禁用筛选器，避免用户修改列表视图。 */
  disabled?: boolean;
  /** sm 用于紧凑的表单/参数行，md 为默认尺寸 */
  size?: 'sm' | 'md';
}

export default function FilterSelect<T extends string>({
  value,
  options,
  onChange,
  className = '',
  menuClassName = '',
  disabled = false,
  size = 'md',
}: FilterSelectProps<T>) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const [menuPosition, setMenuPosition] = useState<{ top: number; left: number; width: number; maxWidth: number } | null>(null);

  const selectedLabel = useMemo(() => {
    return options.find((item) => item.value === value)?.label ?? '';
  }, [options, value]);

  useEffect(() => {
    if (!open) return;

    function updatePosition() {
      if (!triggerRef.current) return;
      const rect = triggerRef.current.getBoundingClientRect();
      setMenuPosition({
        top: rect.bottom + 6,
        left: rect.left,
        width: rect.width,
        // 菜单可按内容伸展，但最多到窗口右缘（留 8px 边距），避免长文案溢出屏幕
        maxWidth: Math.max(window.innerWidth - rect.left - 8, rect.width),
      });
    }

    updatePosition();
    window.addEventListener('resize', updatePosition);
    window.addEventListener('scroll', updatePosition, true);
    return () => {
      window.removeEventListener('resize', updatePosition);
      window.removeEventListener('scroll', updatePosition, true);
    };
  }, [open]);

  useEffect(() => {
    function handleClickOutside(event: MouseEvent) {
      const target = event.target as Node;
      const clickedOutsideTrigger = rootRef.current ? !rootRef.current.contains(target) : true;
      const clickedOutsideMenu = menuRef.current ? !menuRef.current.contains(target) : true;
      if (clickedOutsideTrigger && clickedOutsideMenu) {
        setOpen(false);
      }
    }

    function handleEscape(event: KeyboardEvent) {
      if (event.key === 'Escape') {
        setOpen(false);
      }
    }

    window.addEventListener('mousedown', handleClickOutside);
    window.addEventListener('keydown', handleEscape);
    return () => {
      window.removeEventListener('mousedown', handleClickOutside);
      window.removeEventListener('keydown', handleEscape);
    };
  }, []);

  const isSmall = size === 'sm';
  const triggerClassName = isSmall
    ? 'h-6 pl-2 pr-6 rounded text-[11px]'
    : 'h-8 pl-3 pr-8 rounded-md text-[12px]';

  return (
    <div ref={rootRef} className={`relative ${className}`}>
      <button
        ref={triggerRef}
        type="button"
        onClick={() => setOpen((prev) => !prev)}
        disabled={disabled}
        className={`w-full min-w-[72px] text-left bg-[var(--bg-input)] text-[var(--text-primary)] hover:bg-[var(--bg-hover)] transition-colors border border-[var(--border-color)] focus:outline-none focus:ring-2 focus:ring-[var(--color-primary)]/30 disabled:cursor-default disabled:opacity-60 whitespace-nowrap ${triggerClassName}`}
        aria-haspopup="listbox"
        aria-expanded={open}
      >
        <span className="block truncate">{selectedLabel}</span>
      </button>

      <ChevronDown
        className={`pointer-events-none absolute right-2 top-1/2 -translate-y-1/2 ${isSmall ? 'w-3 h-3' : 'w-3.5 h-3.5'} text-[var(--text-tertiary)] transition-transform ${open ? 'rotate-180' : ''}`}
      />

      {open && menuPosition && createPortal(
        <div
          ref={menuRef}
          className={`glass-popover flex flex-col absolute top-[calc(100%+6px)] left-0 z-50 overflow-hidden rounded-md bg-[var(--bg-modal)] shadow-[var(--shadow-md)] ring-1 ring-[var(--border-color)] ${menuClassName}`}
          style={{
            position: 'fixed',
            top: menuPosition.top,
            left: menuPosition.left,
            /* 宽度不小于触发器，内容更长时按内容伸展（封顶见 maxWidth），
               避免长文案（如「Other drives (D/E/F)」）在菜单里折成两行 */
            minWidth: menuPosition.width,
            width: 'max-content',
            maxWidth: menuPosition.maxWidth,
            zIndex: 2000,
          }}
          role="listbox"
        >
          {options.map((option) => {
            const selected = option.value === value;
            return (
              <button
                key={option.value}
                type="button"
                onClick={() => {
                  onChange(option.value);
                  setOpen(false);
                }}
                className={`w-full h-8 px-3 text-left text-[12px] inline-flex items-center justify-between gap-2 overflow-hidden transition-colors ${selected
                  ? 'text-[var(--color-primary)] bg-[var(--color-primary-light)]/70'
                  : 'text-[var(--text-primary)] hover:bg-[var(--bg-hover)]'
                }`}
                role="option"
                aria-selected={selected}
              >
                <span className="truncate">{option.label}</span>
                {selected && <Check className="w-3.5 h-3.5 flex-shrink-0" />}
              </button>
            );
          })}
        </div>
      , document.body)}
    </div>
  );
}
