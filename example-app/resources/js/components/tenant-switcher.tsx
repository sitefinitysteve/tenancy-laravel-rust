import { Link, router, usePage } from '@inertiajs/react';
import { Building2, Check, ChevronsUpDown, Plus } from 'lucide-react';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuLabel,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { SidebarMenu, SidebarMenuButton, SidebarMenuItem } from '@/components/ui/sidebar';
import { useCurrentTenant } from '@/hooks/use-current-tenant';
import { useIsMobile } from '@/hooks/use-mobile';
import type { Tenant } from '@/types';

export function TenantSwitcher() {
    const { url, props } = usePage();
    const isMobile = useIsMobile();
    const current = useCurrentTenant();
    const tenants = props.tenants ?? [];

    // Stay on the same page at the other tenant: /acme/dashboard becomes /globex/dashboard.
    const switchTo = (tenant: Tenant) => {
        const prefix = current ? `/${current.slug}/` : null;

        router.visit(
            prefix && url.startsWith(prefix)
                ? `/${tenant.slug}/${url.slice(prefix.length)}`
                : `/${tenant.slug}/dashboard`,
        );
    };

    return (
        <SidebarMenu>
            <SidebarMenuItem>
                <DropdownMenu>
                    <DropdownMenuTrigger asChild>
                        <SidebarMenuButton
                            size="lg"
                            className="data-[state=open]:bg-sidebar-accent data-[state=open]:text-sidebar-accent-foreground"
                            data-test="tenant-switcher-trigger"
                        >
                            <div className="flex aspect-square size-8 items-center justify-center rounded-md bg-sidebar-primary text-sm font-semibold text-white dark:text-black">
                                {current?.name.charAt(0) ?? <Building2 className="size-4" />}
                            </div>
                            <div className="grid flex-1 text-left text-sm leading-tight">
                                <span className="truncate font-semibold">{current?.name ?? 'No tenants'}</span>
                                <span className="truncate text-xs text-muted-foreground">
                                    {current ? `/${current.slug}` : 'Create one to start'}
                                </span>
                            </div>
                            <ChevronsUpDown className="ml-auto" />
                        </SidebarMenuButton>
                    </DropdownMenuTrigger>
                    <DropdownMenuContent
                        className="w-(--radix-dropdown-menu-trigger-width) min-w-56 rounded-lg"
                        side={isMobile ? 'bottom' : 'right'}
                        align="start"
                        sideOffset={4}
                    >
                        <DropdownMenuLabel className="text-xs text-muted-foreground">Your tenants</DropdownMenuLabel>
                        {tenants.map((tenant) => (
                            <DropdownMenuItem
                                key={tenant.id}
                                className="cursor-pointer gap-2 p-2"
                                data-test="tenant-switcher-item"
                                onSelect={() => switchTo(tenant)}
                            >
                                <div className="flex size-6 items-center justify-center rounded-sm border text-xs font-medium">
                                    {tenant.name.charAt(0)}
                                </div>
                                {tenant.name}
                                {current?.id === tenant.id && <Check className="ml-auto size-4" />}
                            </DropdownMenuItem>
                        ))}
                        <DropdownMenuSeparator />
                        <DropdownMenuItem asChild className="cursor-pointer gap-2 p-2">
                            <Link href="/workspaces/create" data-test="tenant-switcher-create">
                                <div className="flex size-6 items-center justify-center rounded-sm border">
                                    <Plus className="size-4" />
                                </div>
                                New workspace
                            </Link>
                        </DropdownMenuItem>
                    </DropdownMenuContent>
                </DropdownMenu>
            </SidebarMenuItem>
        </SidebarMenu>
    );
}
